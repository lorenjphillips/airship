import Foundation

struct HistoryList: Codable, Sendable { let records: [RecentArchive] }
struct LaunchReceipt: Codable, Sendable { let unit: UnitStatus }

struct HistoryPage {
    let host: String
    let recent: [RecentArchive]?
    var records: [RecentArchive]?
    var error: MobileError?
}

public struct HistoryRow: Identifiable, Equatable, Sendable {
    public let host: String
    public let record: RecentArchive
    fileprivate let generation: UUID
    public var id: RecentSession.ID { .archive(host: host, id: record.id) }
    public var title: String { record.title ?? record.name ?? record.id }
    public var started: Date? { date(record.started) }
    public var closed: Date? { date(record.closed) }
    public var key: WriteKey { .resume(host: host, session: record.session_id ?? "") }

    private func date(_ value: Double?) -> Date? {
        let time = seconds(value)
        return time > 0 ? Date(timeIntervalSince1970: time) : nil
    }
}

public enum ThreadDestination: Equatable, Sendable {
    case chat(UnitReference), review(HistoryRow), unavailable(String)
}

public struct ResumeReview: Identifiable, Equatable, Sendable {
    public let id = UUID()
    public let row: HistoryRow
    public let name: String
    fileprivate let expires = ContinuousClock.now + .seconds(300)
}

extension MobileStore {
    public func history(on host: String, matching query: String = "") -> [HistoryRow] {
        guard validHost(host), let machine = self.host(host) else { return [] }
        let page = historyPage?.host == host ? historyPage?.records : nil
        let records = page ?? Array((machine.history ?? []).prefix(20))
        let grouped = Dictionary(grouping: records, by: \.id)
        return records.compactMap { record in
            guard grouped[record.id]?.count == 1, record.host == nil || record.host == host,
                  !record.id.isEmpty, query.isEmpty || [record.title, record.name, record.id, record.cwd, record.moved_to]
                    .contains(where: { $0?.localizedCaseInsensitiveContains(query) == true }) else { return nil }
            return HistoryRow(host: host, record: record, generation: generation)
        }
    }

    public func historyError(on host: String) -> MobileError? {
        historyPage?.host == host ? historyPage?.error : nil
    }

    public func loadingHistory(on host: String) -> Bool { reads.loading.contains(.history(host)) }

    public func loadHistory(on id: String) async {
        guard let client, availability(of: .historyRead, on: id) == .available, !Task.isCancelled else { return }
        let current = generation
        let recent = host(id)?.history
        let ticket = reads.start(host: "", kind: .history, request: .history(id)) { [weak self] in
            var page = HistoryPage(host: id, recent: recent)
            do {
                let result = try await client.request(.history(on: id))
                let records = result.value.records
                guard result.partial == nil, records.count <= 100, Set(records.map(\.id)).count == records.count,
                      records.allSatisfy({ $0.host == nil || $0.host == id }) else {
                    throw MobileError(.invalidResponse, "Incomplete or mismatched history.")
                }
                page.records = records
            } catch {
                page.error = error as? MobileError ?? MobileError(.server, "History unavailable.")
            }
            guard let self, !Task.isCancelled, generation == current, host(id)?.history == recent,
                  availability(of: .historyRead, on: id) == .available else { return }
            historyPage = page
            reconcileHistory()
        }
        if let ticket { await reads.wait(for: ticket) }
        else { historyPage = HistoryPage(host: id, recent: recent, error: MobileError(.server, "Other reads in progress. Try again shortly.")) }
    }

    func resetHistory() {
        closeSearch()
        historyPage = nil
        resumeReview = nil
        pendingResume = nil
    }

    func retainResume(_ state: WriteState, on id: String, session: String) -> Bool {
        guard let machine = host(id) else { return false }
        if case .succeeded = state { return !machine.acceptsWrites || machine.units == nil }
        return machine.history?.contains { $0.session_id == session } == true ||
            (historyPage?.host == id && historyPage?.records?.contains { $0.session_id == session } == true)
    }

    func reconcileHistory() {
        reconcileSearch()
        for case .history(let id) in reads.loading where availability(of: .historyRead, on: id) != .available {
            reads.cancel(host: "", kind: .history, request: .history(id))
        }
        if let page = historyPage, availability(of: .historyRead, on: page.host) != .available ||
            host(page.host)?.history != page.recent { historyPage = nil }
        if let active = resumeReview, !active.invalidated,
           resumeIssue(active.review.row, name: active.review.name) != nil {
            resumeReview?.invalidated = true
        }
    }

    public func destination(for id: RecentSession.ID) -> ThreadDestination {
        switch id {
        case .live(let target):
            guard isLive(target), unit(target) != nil else { return .unavailable("Session unavailable.") }
            return .chat(target)
        case .archive(let host, _):
            guard let row = history(on: host).first(where: { $0.id == id }) else {
                return .unavailable("History record missing or expired.")
            }
            return resolve(row)
        }
    }

    public func destination(for row: HistoryRow) -> ThreadDestination {
        guard history(on: row.host).contains(row) else { return .unavailable("History changed. Select the thread again.") }
        return resolve(row)
    }

    public func historyAction(_ row: HistoryRow) -> String {
        switch resolve(row) {
        case .chat(let target): "Open \(target.unit)"
        case .review: "Resume…"
        case .unavailable(let reason): reason
        }
    }

    private func resolve(_ row: HistoryRow) -> ThreadDestination {
        let archive = row.record
        let destination = archive.moved_to ?? row.host
        let moveNotice = archive.moved_to.map { "Moved to \($0). Check the destination host." }
        guard let session = archive.session_id, !session.isEmpty else {
            return .unavailable(moveNotice ?? "No saved session.")
        }
        guard isLiveHost(destination), let units = host(destination)?.units else {
            return .unavailable(moveNotice ?? "Host unavailable.")
        }
        let open = units.filter { $0.session_id == session }
        if let first = open.first {
            guard open.count == 1, let target = first.reference(on: destination), unit(target) != nil else {
                return .unavailable("Multiple or invalid open sessions. Check on Mac.")
            }
            return .chat(target)
        }
        if let moveNotice { return .unavailable(moveNotice) }
        guard archive.resumable == true, archive.delivery_unsettled != true,
              archive.id.range(of: "^h-[0-9a-f]{12}\\z", options: .regularExpression) != nil else {
            return .unavailable("Cannot resume this archive. Check on Mac.")
        }
        guard capabilities.contains(.historyResume), host(row.host)?.permissions?.read_only != true else {
            return .unavailable("Resume is disabled on this host.")
        }
        return .review(row)
    }

    private func isLiveHost(_ id: String) -> Bool {
        phase == .online && isForeground && host(id)?.acceptsWrites == true
    }

    public func resumeIssue(_ row: HistoryRow, name: String) -> String? {
        switch destination(for: row) {
        case .chat: return "This thread is already open."
        case .unavailable(let reason): return reason
        case .review: break
        }
        guard (try? UnitReference(host: row.host, unit: name)) != nil else {
            return "Choose a valid name of up to 40 letters, digits, underscores or hyphens."
        }
        if host(row.host)?.units?.contains(where: { $0.displayName == name || $0.unit_id == name }) == true {
            return "Name in use. Choose another name."
        }
        if case .succeeded = writeStates[row.key] { return "Resumed. Waiting for the session in status." }
        if loadingHistory(on: row.host) { return "Refreshing history…" }
        if mutationRefreshPending || !maySubmit(row.key) { return "Check the current operation before resuming." }
        return nil
    }

    public func reviewResume(_ row: HistoryRow, name: String) -> ResumeReview? {
        guard resumeIssue(row, name: name) == nil else { return nil }
        let review = ResumeReview(row: row, name: name)
        resumeReview = (review, false)
        return review
    }

    public func cancelResume(_ review: ResumeReview) {
        if resumeReview?.review == review { resumeReview = nil }
        if pendingResume?.review == review { pendingResume = nil }
    }

    public func confirmResume(_ review: ResumeReview) async {
        await confirmResume(review, at: .now)
    }

    func confirmResume(_ review: ResumeReview, at now: ContinuousClock.Instant) async {
        let row = review.row
        guard !Task.isCancelled, let active = resumeReview, active.review == review else { return }
        resumeReview = nil
        guard !active.invalidated, review.expires > now, resumeIssue(row, name: review.name) == nil else {
            reportChange(row.key, "Review expired or history changed. Review again.")
            return
        }
        pendingResume = (review, nil)
        var target: UnitReference?
        let success = await write(row.key, text: nil) { client in
            let receipt = try await client.request(.resume(review)).value.unit
            guard receipt.name == review.name, receipt.session_id == row.record.session_id,
                  let ref = receipt.reference(on: row.host),
                  ref.unitID?.range(of: "^u-[0-9a-f]{32}\\z", options: .regularExpression) != nil else {
                throw MobileError.uncertain
            }
            target = ref
            return "Resumed \(review.name)"
        }
        guard row.generation == generation else { return }
        if pendingResume?.review == review { pendingResume = success ? (review, target) : nil }
        mutationRefreshPending = true
        await refresh()
    }

    public var resumedThread: UnitReference? {
        guard let (review, target) = pendingResume, let target, isLive(target),
              unit(target)?.session_id == review.row.record.session_id else { return nil }
        return target
    }

    public func takeResumedThread(_ review: ResumeReview) -> UnitReference? {
        guard pendingResume?.review == review, let target = resumedThread else { return nil }
        pendingResume = nil
        return target
    }
}
