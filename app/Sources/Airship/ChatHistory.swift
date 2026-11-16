import Foundation
import Observation

extension TranscriptEvent {
    func sameContent(as other: TranscriptEvent) -> Bool {
        id == other.id && ts == other.ts && kind == other.kind && text == other.text && truncated == other.truncated
            && model == other.model && tool == other.tool && attachments == other.attachments
    }
}

struct ChatItem: Equatable, Identifiable {
    var event: TranscriptEvent
    var document: MarkdownDocument
    var diff: [String]
    var id: String { event.id }
    init(_ event: TranscriptEvent, reusing prior: ChatItem? = nil) {
        self.event = event
        if let prior, prior.event.text == event.text { document = prior.document }
        else { document = ChatPreparation.shared.take(event.text ?? "") ?? MarkdownDocument.parse(event.text ?? "") }
        if let prior, prior.event.tool?.result?.diff == event.tool?.result?.diff { diff = prior.diff }
        else { diff = event.tool?.result?.diff?.components(separatedBy: "\n") ?? [] }
    }
}

final class ChatPreparation: @unchecked Sendable {
    static let shared = ChatPreparation()
    private let lock = NSLock()
    private var documents: [String: MarkdownDocument] = [:]
    private var order: [String] = []
    func prepare(_ events: [TranscriptEvent]) {
        for event in events.suffix(ChatHistory.limit) {
            guard let text = event.text, !text.isEmpty, lock.withLock({ documents[text] == nil }) else { continue }
            let parsed = MarkdownDocument.parse(text)
            lock.withLock {
                guard documents[text] == nil else { return }
                documents[text] = parsed; order.append(text)
                if order.count > ChatHistory.limit { documents.removeValue(forKey: order.removeFirst()) }
            }
        }
    }
    func take(_ text: String) -> MarkdownDocument? {
        lock.withLock {
            guard let parsed = documents.removeValue(forKey: text) else { return nil }
            order.removeAll { $0 == text }
            return parsed
        }
    }
}

@Observable final class ChatHistory {
    static let limit = 400
    static let slack = 100
    private(set) var items: [ChatItem] = []
    private var indices: [String: Int] = [:]
    private var held: [TranscriptEvent] = []
    private var anchors: [String: String] = [:]
    private var anchorAttempt = 0
    private(set) var epoch = 0
    private(set) var session: String?
    static let resetWindow: TimeInterval = 30
    @ObservationIgnored var refetched = Date.distantPast
    private(set) var preparations = 0
    private(set) var expanded: Set<String> = []
    var before: String?
    private(set) var browsing = false
    var pending: Int { held.count }
    var revision = 0

    func reset() {
        items = []; indices = [:]; held = []; anchors = [:]; anchorAttempt = 0; expanded = []
        before = nil; browsing = false; revision += 1; epoch += 1; session = nil
    }

    func browse() { browsing = true }

    func follow() {
        let waiting = held
        guard browsing || !waiting.isEmpty else { return }
        browsing = false; held = []
        if !waiting.isEmpty { apply(waiting) }
        let count = items.count
        trim(force: true)
        if items.count != count { reindex() }
        revision += 1
    }

    func toggle(_ id: String) {
        if expanded.remove(id) == nil { expanded.insert(id) }
    }

    func apply(_ events: [TranscriptEvent], earlier: Bool = false) {
        var additions: [ChatItem] = []
        var changed = false
        let window = earlier ? Array(events.prefix(Self.limit)) : Array(events.suffix(Self.limit))
        let latest = Dictionary(window.map { ($0.id, $0) }, uniquingKeysWith: { _, last in last })
        var processed = Set<String>()
        for raw in window {
            guard processed.insert(raw.id).inserted, let event = latest[raw.id] else { continue }
            if let index = indices[event.id] {
                if !items[index].event.sameContent(as: event) { items[index] = ChatItem(event, reusing: items[index]); preparations += 1; changed = true }
            } else if browsing && !earlier {
                if let waiting = held.firstIndex(where: { $0.id == event.id }) { held[waiting] = event } else { held.append(event) }
            } else {
                additions.append(ChatItem(event)); preparations += 1; changed = true
            }
        }
        if held.count > Self.limit { held.removeFirst(held.count - Self.limit) }
        guard changed else { return }
        if earlier { items.insert(contentsOf: additions, at: 0) }
        else { items.append(contentsOf: additions); if !browsing { trim() } }
        reindex()
        revision += 1
    }

    func replace(_ page: TranscriptPage) {
        let cached = Dictionary(items.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        var seen = Set<String>()
        items = (page.events ?? []).suffix(Self.limit).filter { seen.insert($0.id).inserted }.map { event in
            if let item = cached[event.id], item.event.sameContent(as: event) { return item }
            preparations += 1; return ChatItem(event, reusing: cached[event.id])
        }
        reindex()
        expanded = expanded.filter { indices[$0] != nil }
        anchors = [:]; anchorAttempt = 0; epoch += 1; session = page.session_id
        learn(page)
        before = page.before; browsing = false; held = []; revision += 1
    }

    func learn(_ page: TranscriptPage) {
        if let before = page.before, let first = page.events?.first?.id { anchors[first] = before }
    }

    var wantsAnchor: Bool {
        !browsing && items.count - Self.limit > Self.slack && items.count >= anchorAttempt + Self.slack
    }

    func anchorRequested() { anchorAttempt = items.count }

    func anchor(_ page: TranscriptPage) {
        learn(page)
        guard !browsing else { return }
        let count = items.count
        trim(force: true)
        if items.count != count { reindex(); revision += 1 }
    }

    private func trim(force: Bool = false) {
        let overflow = items.count - Self.limit
        guard overflow > 0, force || overflow > Self.slack else { return }
        guard let (id, index) = anchors.compactMap({ id, _ in indices[id].map { (id, $0) } }).filter({ $0.1 > 0 && $0.1 <= overflow }).max(by: { $0.1 < $1.1 }),
              let token = anchors[id] else { return }
        for item in items.prefix(index) { expanded.remove(item.id); anchors.removeValue(forKey: item.id) }
        items.removeFirst(index)
        before = token; anchorAttempt = 0
    }

    private func reindex() {
        indices = Dictionary(items.enumerated().map { ($0.element.id, $0.offset) }, uniquingKeysWith: { first, _ in first })
    }
}
