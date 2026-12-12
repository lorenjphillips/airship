import Foundation

public struct SearchHit: Codable, Sendable, Identifiable, Equatable {
    public let host, unit, runtime, session_id, event_id, snippet: String
    public let title: String?
    public let ts: Double?
    let ranges: [[Int]]?

    public var id: [String] { [host, unit, runtime, session_id, event_id] }
    public var label: String { "\(host):\(unit) · \(session_id)" }

    public var preview: AttributedString {
        var text = AttributedString(snippet)
        let scalars = snippet.unicodeScalars
        for pair in ranges ?? [] where pair.count == 2 && pair[0] >= 0 && pair[0] < pair[1] && pair[1] <= scalars.count {
            let start = scalars.index(scalars.startIndex, offsetBy: pair[0])
            let end = scalars.index(scalars.startIndex, offsetBy: pair[1])
            if let lower = AttributedString.Index(start, within: text),
               let upper = AttributedString.Index(end, within: text) {
                text[lower..<upper].inlinePresentationIntent = .stronglyEmphasized
            }
        }
        return text
    }

    fileprivate var valid: Bool {
        (try? UnitReference(host: host, unit: unit)) != nil && !session_id.isEmpty && session_id.utf8.count <= 256
            && event_id.utf8.count <= 512 && runtime.utf8.count <= 256 && snippet.utf8.count <= 4096
            && (title?.utf8.count ?? 0) <= 4096 && (ranges ?? []).count <= 32 && (ranges ?? []).allSatisfy { $0.count == 2 }
    }
}

struct SearchPage: Codable, Sendable {
    let results: [SearchHit]
    let complete: Bool
    let before: String?
    let warnings: [String]?
}

public struct SearchContext: Sendable {
    public let hit: SearchHit
    public let latest: Bool
    public fileprivate(set) var events: [TranscriptEvent] = []
    public fileprivate(set) var error: MobileError?
    public var anchor: String? { latest ? events.last?.id : hit.event_id }
}

public struct MessageSearch: Sendable {
    public fileprivate(set) var query = ""
    public fileprivate(set) var results: [SearchHit] = []
    public fileprivate(set) var warnings: [String] = []
    public fileprivate(set) var error: MobileError?
    public fileprivate(set) var indexing = false
    public fileprivate(set) var searched = false
    public fileprivate(set) var context: SearchContext?
    fileprivate var before: String?
    public var hasMore: Bool { before != nil }
    public var atLimit: Bool { results.count == 300 }

    fileprivate mutating func merge(_ response: ReadResult<SearchPage>) throws {
        let page = response.value
        guard page.results.count <= 30, page.results.allSatisfy(\.valid) else {
            throw MobileError(.invalidResponse, "Invalid search results.")
        }
        var seen = Set(results.map(\.id))
        for hit in page.results where !atLimit && seen.insert(hit.id).inserted {
            results.append(hit)
        }
        searched = true
        indexing = !atLimit && !page.complete && response.partial == nil
        let failed = response.partial?.details?.hosts ?? [:]
        var notes = (page.warnings ?? []) + response.warnings.compactMap(\.message)
        if let issue = response.partial {
            notes.insert(issue.message ?? "Partial results", at: 0)
            notes += failed.keys.sorted().map { "\($0) · \(failed[$0]?.message ?? "Unavailable")" }
        }
        for note in notes where warnings.count < 20 {
            let short = String(note.prefix(512))
            if !warnings.contains(short) { warnings.append(short) }
        }
        if before != nil && failed.values.contains(where: { Self.expired($0.code) }) {
            expire()
        } else {
            before = atLimit ? nil : page.before
            if let before, (try? CompanionRequest<SearchPage>.search(query, before: before)) == nil {
                expire()
            }
        }
    }

    fileprivate static func expired(_ code: String?) -> Bool {
        ["invalid_value", "cursor_expired", "resync_required"].contains(code ?? "")
    }

    fileprivate mutating func expire() {
        before = nil
        indexing = false
        error = MobileError(.server, "Search continuation unavailable. Search again for fresh results.")
    }
}

extension MobileStore {
    public var searching: Bool { reads.loading.contains(.search) }

    public func editSearch(_ query: String) {
        guard !search.query.utf8.elementsEqual(query.utf8) else { return }
        closeSearch()
        search.query = query
    }

    public func closeSearch() {
        cancelSearchRead()
        search = MessageSearch()
    }

    private func cancelSearchRead() {
        if searching { reads.cancel(host: "", kind: .search, request: .search) }
    }

    func reconcileSearch() {
        if availability(of: .search) != .available, searching || !search.query.isEmpty { closeSearch() }
        else if let context = search.context, availability(of: .transcript, on: context.hit.host) != .available {
            backToResults()
        }
    }

    public func searchMessages(more: Bool = false) {
        guard let client, availability(of: .search) == .available, !searching, search.context == nil,
              !more || search.hasMore else { return }
        let query = search.query
        if !more { search = MessageSearch(query: query) }
        let before = search.before
        let current = generation
        search.error = nil
        let ticket = reads.start(host: "", kind: .search, request: .search) { [weak self] in
            do {
                let page = try await client.request(.search(query, before: before))
                guard let self, !Task.isCancelled, generation == current else { return }
                try search.merge(page)
            } catch {
                guard let self, !Task.isCancelled, generation == current else { return }
                let issue = error as? MobileError ?? MobileError(.server, "Search unavailable.")
                if more && MessageSearch.expired(issue.code) { search.expire() }
                else { search.error = issue }
            }
        }
        if ticket == nil { search.error = MobileError(.server, "Other reads in progress. Try again shortly.") }
    }

    public func backToResults() {
        cancelSearchRead()
        search.context = nil
    }

    public func openHit(_ hit: SearchHit, latest: Bool = false) {
        guard let client, search.results.contains(hit), availability(of: .search) == .available,
              availability(of: .transcript, on: hit.host) == .available else { return }
        cancelSearchRead()
        let tail = latest || hit.event_id.isEmpty
        search.context = SearchContext(hit: hit, latest: tail)
        let current = generation
        let ticket = reads.start(host: "", kind: .search, request: .search) { [weak self] in
            do {
                let target = try UnitReference(host: hit.host, unit: hit.unit)
                let binding = TranscriptBinding(target, UnitStatus(session_id: hit.session_id, runtime: hit.runtime))
                let read = try await client.transcript(binding, tail ? .tail : .around(hit.event_id), session: hit.session_id)
                let events = read.value.events
                guard read.partial == nil, read.value.reason == nil, !events.isEmpty, events.count <= 41,
                      Set(events.map(\.id)).count == events.count, tail || events.contains(where: { $0.id == hit.event_id }) else {
                    throw MobileError(.invalidResponse, "Message context is no longer available.")
                }
                guard let self, !Task.isCancelled, generation == current else { return }
                search.context?.events = events
            } catch {
                guard let self, !Task.isCancelled, generation == current else { return }
                search.context?.error = error as? MobileError ?? MobileError(.server, "Context unavailable.")
            }
        }
        if ticket == nil { search.context?.error = MobileError(.server, "Other reads in progress. Try again shortly.") }
    }

    public var canReturnToLatest: Bool {
        guard let hit = search.context?.hit, let target = timelineTarget, target == selectedUnit,
              target.host == hit.host, let status = unit(target), status.displayName == hit.unit,
              (status.session_id ?? timeline.session) == hit.session_id,
              status.runtime == nil || status.runtime == hit.runtime else { return false }
        return availability(of: .transcript, on: hit.host) == .available
    }

    public func returnToLatest() {
        guard canReturnToLatest, !Task.isCancelled else { return }
        closeSearch()
        transcripts.cancel()
        _ = requestTranscript(.tail, scheduled: false)
    }
}
