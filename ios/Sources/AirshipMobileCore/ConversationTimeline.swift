import Foundation

public struct ConversationTimeline: Sendable {
    static let limit = 400
    static let byteLimit = 4 * 1024 * 1024

    public private(set) var events: [TranscriptEvent] = []
    public private(set) var session: String?
    public private(set) var anchor: String?
    public private(set) var reason: String?
    public var unavailableText: String? {
        switch reason {
        case "runtime_unsupported": "Chat isn’t available for this runtime."
        case "session_unknown": "This conversation hasn’t been identified yet."
        case "transcript_missing": "This conversation’s transcript isn’t available yet."
        case let code: code.map { "Chat unavailable · \($0)" }
        }
    }
    public private(set) var needsLatest = false
    public var pendingCount: Int { pending.count }
    public var canLoadEarlier: Bool { earlier != nil }
    public var browsing: Bool { anchor != nil }
    public private(set) var positionRevision = UUID()
    public private(set) var expanded: Set<String> = []
    public private(set) var whole: Set<String> = []
    public internal(set) var failedFull: Set<String> = []
    private var pending: Set<String> = []
    private var browsingCursor: String?
    private(set) var earlier: TranscriptRead?
    private(set) var cursor: String?
    private(set) var eventBytes = 0
    var bytes: Int {
        let metadata = [session, anchor, reason, cursor, browsingCursor].reduce(1024) { $0 + ($1?.utf8.count ?? 0) }
        return pending.reduce(metadata + eventBytes + (expanded.count + whole.count + failedFull.count) * 64) { $0 + $1.utf8.count }
    }

    mutating func toggle(_ id: String, revealing event: String? = nil) {
        guard events.contains(where: { $0.id == ToolRun.event(id) && ($0.kind == "thinking" || $0.kind == "tool") }) else { return }
        let change = disclosure(id, revealing: event)
        if change.open { expanded.subtract(change.keys) } else { expanded.formUnion(change.keys) }
    }

    mutating func showAll(_ id: String) {
        guard events.contains(where: { $0.id == id && $0.kind == "tool" }) else { return }
        whole.insert(id)
    }

    var refresh: TranscriptRead? {
        if !browsing, needsLatest { return .tail }
        if let cursor { return .after(cursor) }
        return browsing ? nil : .tail
    }

    mutating func browse(at id: String) {
        guard events.contains(where: { $0.id == ToolRun.event(id) }) else { return }
        if !browsing { browsingCursor = cursor }
        anchor = id
    }

    mutating func resumeLive() -> TranscriptRead? {
        guard browsing else { return nil }
        anchor = nil
        pending.removeAll()
        cursor = browsingCursor
        browsingCursor = nil
        return refresh
    }

    mutating func recover(from read: TranscriptRead, issue: MobileError) -> TranscriptRead? {
        guard issue.kind == .invalidInput || ["invalid_value", "cursor_expired", "resync_required"].contains(issue.code ?? "") else {
            return nil
        }
        switch read {
        case .around:
            earlier = nil
            return nil
        case .before:
            return events.first.map { .around($0.id) }
        case .after where browsing:
            cursor = nil
            needsLatest = true
            return nil
        case .after: return .tail
        case .tail, .full: return nil
        }
    }

    mutating func apply(_ page: TranscriptPage, for read: TranscriptRead) throws {
        let invalid = MobileError(.invalidResponse, "Conversation history changed.", code: "invalid_value")
        guard (page.before?.utf8.count ?? 0) <= 1024, (page.cursor?.utf8.count ?? 0) <= 1024,
              (page.session_id?.utf8.count ?? 0) <= 256, (page.reason?.utf8.count ?? 0) <= 512 else {
            throw invalid
        }
        if let reason = page.reason {
            self.reason = reason
            return
        }
        guard page.events.allSatisfy({ $0.bytes <= Self.byteLimit }) else {
            throw MobileError(.invalidResponse, "Message exceeds the timeline limit.")
        }
        let previous: (expanded: Set<String>, whole: Set<String>) = session == page.session_id ? (expanded, whole) : ([], [])
        switch read {
        case .tail:
            replace(page)
        case .after:
            guard session == page.session_id else { throw invalid }
            if browsing {
                updateWhileBrowsing(page)
            } else if page.reset == true {
                replace(page)
            } else {
                guard page.cursor != nil else { throw invalid }
                merge(page.events, prepend: false)
                if !page.events.isEmpty { positionRevision = UUID() }
                cursor = page.cursor
            }
        case .before(let token):
            guard page.before != token, session == page.session_id else { throw invalid }
            earlier = page.before.map(TranscriptRead.before)
            merge(page.events, prepend: true)
            positionRevision = UUID()
        case .around(let id):
            guard session == page.session_id, let index = page.events.firstIndex(where: { $0.id == id }) else {
                throw invalid
            }
            earlier = page.before.map(TranscriptRead.before)
            merge(Array(page.events[..<index]), prepend: true)
            positionRevision = UUID()
        case .full(let id):
            guard session == page.session_id, page.events.count == 1, let event = page.events.first,
                  event.id == id, event.truncated == false, let index = events.firstIndex(where: { $0.id == id }) else {
                throw MobileError(.invalidResponse, "Full message unavailable.")
            }
            let size = eventBytes + event.bytes - events[index].bytes
            guard size <= Self.byteLimit else { throw MobileError(.invalidResponse, "Full message exceeds the timeline limit.") }
            events[index] = event
            eventBytes = size
            showAll(id)
            if event.kind == "thinking" { expanded.insert(id) }
        }
        if !previous.expanded.isEmpty {
            let retained = Set(events.lazy.filter { $0.kind == "thinking" || $0.kind == "tool" }.map(\.id))
            expanded = previous.expanded.union(expanded).filter { retained.contains(ToolRun.event($0)) }
        }
        if !previous.whole.isEmpty {
            whole = previous.whole.union(whole).intersection(events.lazy.filter { $0.kind == "tool" }.map(\.id))
        }
        if !failedFull.isEmpty {
            failedFull.formIntersection(events.lazy.filter { $0.truncated == true }.map(\.id))
        }
        reason = nil
    }

    private mutating func replace(_ page: TranscriptPage) {
        self = Self()
        session = page.session_id
        earlier = page.before.map(TranscriptRead.before)
        cursor = page.cursor
        merge(page.events, prepend: false)
    }

    private var eventPositions: [String: Int] {
        Dictionary(events.enumerated().map { ($1.id, $0) }, uniquingKeysWith: { _, last in last })
    }

    private mutating func updateWhileBrowsing(_ page: TranscriptPage) {
        let positions = eventPositions
        for event in page.events {
            if let index = positions[event.id] {
                let size = eventBytes + event.bytes - events[index].bytes
                if size <= Self.byteLimit {
                    events[index] = event
                    eventBytes = size
                } else {
                    needsLatest = true
                }
            } else if page.reset != true, pending.count < Self.limit {
                pending.insert(event.id)
            }
        }
        needsLatest = needsLatest || page.reset == true || pending.count == Self.limit || page.cursor == nil
        cursor = page.cursor
    }

    private mutating func merge(_ incoming: [TranscriptEvent], prepend: Bool) {
        guard !incoming.isEmpty else { return }
        var positions = eventPositions
        let oldCount = events.count
        for event in incoming {
            if let index = positions[event.id] {
                if event.truncated == true && events[index].truncated == false && prepend { continue }
                eventBytes -= events[index].bytes
                events[index] = event
            } else {
                positions[event.id] = events.count
                events.append(event)
            }
            eventBytes += event.bytes
        }
        if prepend { events = Array(events.dropFirst(oldCount)) + events.prefix(oldCount) }
        var window = events[...]
        let anchored = anchor.map(ToolRun.event)
        while window.count > Self.limit || eventBytes > Self.byteLimit {
            if prepend, window.last?.id != anchored {
                eventBytes -= window.removeLast().bytes
                needsLatest = true
            } else {
                eventBytes -= window.removeFirst().bytes
                earlier = window.first.map { .around($0.id) }
            }
        }
        if window.count != events.count { events = Array(window) }
    }
}

struct TimelineCache {
    private var entries: [(TranscriptBinding, ConversationTimeline)] = []
    var count: Int { entries.count }
    var bytes: Int {
        entries.reduce(0) { total, entry in
            let key = entry.0
            return total + entry.1.bytes + [key.session, key.launch, key.runtime].reduce(0) { $0 + ($1?.utf8.count ?? 0) }
        }
    }

    mutating func save(_ timeline: ConversationTimeline, for key: TranscriptBinding) {
        entries.removeAll { $0.0.target == key.target }
        guard !timeline.events.isEmpty else { return }
        entries.append((key, timeline))
        while count > 4 || bytes > 8 * 1024 * 1024 { entries.removeFirst() }
    }

    mutating func take(_ key: TranscriptBinding) -> ConversationTimeline {
        defer { entries.removeAll { $0.0.target == key.target } }
        return entries.first(where: { $0.0 == key })?.1 ?? ConversationTimeline()
    }
}
