import Foundation
import Observation

struct LaunchPrompt {
    let text: String
    let binding: ConversationBinding
    let deadline = ContinuousClock.now + .seconds(5)

    func inGracePeriod(activity: String?, blocked: String?, now: ContinuousClock.Instant) -> Bool {
        now < deadline && blocked == nil && activity != "needs_you" && activity != "asked"
    }
}

extension TranscriptEvent {
    func sameContent(as other: TranscriptEvent) -> Bool {
        id == other.id && ts == other.ts && kind == other.kind && text == other.text && truncated == other.truncated
            && model == other.model && tool == other.tool && attachments == other.attachments
    }
}

@Observable final class ChatItem: Equatable, Identifiable {
    let id: String
    private(set) var event: TranscriptEvent
    private(set) var kind: String?
    private(set) var document: MarkdownDocument
    private(set) var diff: [String]

    init(_ event: TranscriptEvent) {
        id = event.id
        self.event = event
        kind = event.kind
        document = ChatPreparation.shared.take(event.text ?? "") ?? MarkdownDocument.parse(event.text ?? "")
        diff = event.tool?.result?.diff?.components(separatedBy: "\n") ?? []
    }

    func update(_ event: TranscriptEvent) {
        if self.event.text != event.text {
            document = document.updating(from: self.event.text ?? "", to: event.text ?? "")
        }
        if self.event.tool?.result?.diff != event.tool?.result?.diff {
            diff = event.tool?.result?.diff?.components(separatedBy: "\n") ?? []
        }
        if kind != event.kind { kind = event.kind }
        self.event = event
    }

    static func == (lhs: ChatItem, rhs: ChatItem) -> Bool {
        lhs === rhs || lhs.event.sameContent(as: rhs.event)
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
    private(set) var gaps: [String: Double] = [:]
    private(set) var recoveryAnchor: String?
    private(set) var needsLatest = false
    var canPage: Bool { before != nil || recoveryAnchor != nil }
    var earlierArguments: [String] {
        if let recoveryAnchor { return ["--around", recoveryAnchor] }
        return before.map { ["--before", $0] } ?? []
    }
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
    @ObservationIgnored var scrollAnchor: String?
    private(set) var launchPrompt: LaunchPrompt?
    func beginLaunch(_ text: String, binding: ConversationBinding) {
        guard !text.isEmpty, !items.contains(where: { $0.kind == "user" }) else { return }
        launchPrompt = LaunchPrompt(text: text, binding: binding)
    }
    var byteCount: Int { items.reduce(launchPrompt?.text.utf8.count ?? 0) { $0 + ($1.event.text?.utf8.count ?? 0) + ($1.event.tool?.result?.diff?.utf8.count ?? 0) } }

    func reconcile(_ page: TranscriptPage) {
        if !items.isEmpty, (page.events ?? []).isEmpty { return }
        if !items.isEmpty, session == page.session_id, browsing {
            apply(page.events ?? [])
            learn(page)
        } else {
            let anchor = browsing ? scrollAnchor : nil
            replace(page)
            if let anchor, indices[anchor] != nil { browsing = true; scrollAnchor = anchor }
        }
    }

    func reset() {
        items = []; indices = [:]; held = []; anchors = [:]; anchorAttempt = 0; expanded = []
        scrollAnchor = nil; recoveryAnchor = nil; needsLatest = false; gaps = [:]
        before = nil; browsing = false; revision += 1; epoch += 1; session = nil
    }

    func browse() { browsing = true }

    func resume() { browsing = false }

    func follow() {
        guard !needsLatest else { return }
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
        var rhythmChanged = false
        if browsing && !earlier && events.count > Self.limit { needsLatest = true }
        let window = earlier ? Array(events.prefix(Self.limit)) : Array(events.suffix(Self.limit))
        let latest = Dictionary(window.map { ($0.id, $0) }, uniquingKeysWith: { _, last in last })
        var processed = Set<String>()
        for raw in window {
            guard processed.insert(raw.id).inserted, let event = latest[raw.id] else { continue }
            if let index = indices[event.id] {
                if !items[index].event.sameContent(as: event) { rhythmChanged = rhythmChanged || items[index].kind != event.kind; items[index].update(event); preparations += 1; changed = true }
            } else if browsing && !earlier {
                if let waiting = held.firstIndex(where: { $0.id == event.id }) { held[waiting] = event } else { held.append(event) }
            } else {
                additions.append(ChatItem(event)); preparations += 1; changed = true
            }
        }
        if held.count > Self.limit { held.removeFirst(held.count - Self.limit); needsLatest = true }
        guard changed else { return }
        let count = items.count
        if !additions.isEmpty {
            if earlier { items.insert(contentsOf: additions, at: 0) }
            else { items.append(contentsOf: additions) }
        }
        if earlier && items.count > Self.limit + Self.slack {
            items.removeLast(items.count - Self.limit - Self.slack)
            needsLatest = true
        }
        if !earlier && !browsing { trim() }
        if !additions.isEmpty || items.count != count { reindex() }
        if rhythmChanged && additions.isEmpty { refreshGaps(); reconcilePrompt() }
        revision += 1
    }

    func replace(_ page: TranscriptPage) {
        let cached = Dictionary(items.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        var seen = Set<String>()
        items = (page.events ?? []).suffix(Self.limit).filter { seen.insert($0.id).inserted }.map { event in
            if let item = cached[event.id] {
                if !item.event.sameContent(as: event) { item.update(event); preparations += 1 }
                return item
            }
            preparations += 1
            return ChatItem(event)
        }
        recoveryAnchor = nil; needsLatest = false
        reindex()
        expanded = expanded.filter { indices[$0] != nil }
        anchors = [:]; anchorAttempt = 0; epoch += 1; session = page.session_id
        learn(page)
        before = page.before
        if (page.events?.count ?? 0) > Self.limit { before = nil; recoveryAnchor = items.first?.id }
        browsing = false; held = []; revision += 1
    }

    func prepend(_ page: TranscriptPage) {
        apply(page.events ?? [], earlier: true)
        before = page.before; recoveryAnchor = nil; learn(page)
    }

    func learn(_ page: TranscriptPage) {
        if let before = page.before, let first = page.events?.first?.id, indices[first] != nil { anchors[first] = before }
    }

    var wantsAnchor: Bool {
        !browsing && items.count - Self.limit >= Self.slack && items.count >= anchorAttempt + Self.slack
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
        let boundary = anchors.compactMap { id, token in indices[id].map { ($0, token) } }
            .filter { $0.0 > 0 && $0.0 <= overflow && $0.0 >= overflow - Self.slack }.max { $0.0 < $1.0 }
        let count = boundary?.0 ?? overflow
        items.removeFirst(count)
        before = boundary?.1
        recoveryAnchor = boundary == nil ? items.first?.id : nil
        anchorAttempt = 0
    }

    private func reconcilePrompt() {
        if launchPrompt != nil, items.contains(where: { $0.kind == "user" }) { launchPrompt = nil }
    }

    private func reindex() {
        reconcilePrompt()
        indices = Dictionary(items.enumerated().map { ($0.element.id, $0.offset) }, uniquingKeysWith: { first, _ in first })
        expanded = expanded.filter { indices[$0] != nil }
        anchors = anchors.filter { indices[$0.key] != nil }
        refreshGaps()
    }

    private func refreshGaps() {
        gaps = Dictionary(uniqueKeysWithValues: items.enumerated().map { index, item in
            (item.id, Self.gap(after: item.kind, before: index + 1 < items.count ? items[index + 1].kind : nil))
        })
    }

    static func gap(after kind: String?, before next: String?) -> Double {
        let step = kind == "tool" || kind == "thinking"
        let nextStep = next == "tool" || next == "thinking"
        guard let next else { return step ? 12 : 20 }
        if kind == "user" || next == "user" { return 24 }
        if kind == "notice" || next == "notice" { return 16 }
        if step && nextStep { return 6 }
        if step || nextStep { return 14 }
        return 18
    }
}
