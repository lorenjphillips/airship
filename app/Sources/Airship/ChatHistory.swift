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

private func stringBytes(_ strings: String?...) -> Int {
    strings.reduce(0) { $0 + ($1?.utf8.count ?? 0) }
}

private extension MarkdownBlock {
    var payloadBytes: Int {
        switch self {
        case .paragraph(let text), .source(let text), .heading(_, let text): return text.utf8.count
        case .code(let language, let text): return stringBytes(language, text)
        case .list(_, _, let items): return items.reduce(0) { $0 + $1.blockBytes }
        case .quote(let blocks): return blocks.blockBytes
        case .table(let header, _, let rows):
            return rows.reduce(header.stringBytes) { $0 + $1.stringBytes }
        case .rule: return 0
        }
    }
}

private extension Array where Element == MarkdownBlock {
    var blockBytes: Int { reduce(0) { $0 + $1.payloadBytes } }
}

private extension Array where Element == String {
    var stringBytes: Int { reduce(0) { $0 + $1.utf8.count } }
}

extension TranscriptEvent {
    var payloadBytes: Int {
        var bytes = stringBytes(id, kind, text, model, unit_id, launch_id, session_id)
        if let tool {
            bytes += stringBytes(tool.call_id, tool.name, tool.category, tool.title, tool.status, tool.input?.text,
                                 tool.result?.text, tool.result?.diff, tool.progress?.latest)
        }
        for attachment in attachments ?? [] {
            bytes += stringBytes(attachment.name, attachment.host_path, attachment.kind, attachment.delivery, attachment.host)
        }
        return bytes + (prepared?.bytes ?? 0)
    }

    var toolFailed: Bool { kind == "tool" && ["error", "interrupted", "unconfirmed"].contains(tool?.state(live: true) ?? "") }

    func sameContent(as other: TranscriptEvent) -> Bool {
        id == other.id && ts == other.ts && kind == other.kind && text == other.text && truncated == other.truncated
            && model == other.model && tool == other.tool && attachments == other.attachments
    }
}

@Observable final class ChatItem: Equatable, Identifiable {
    let id: String
    private(set) var event: TranscriptEvent
    private(set) var kind: String?
    private(set) var failed: Bool
    private(set) var markdown: PreparedMarkdown
    var document: MarkdownDocument { markdown.document }
    private(set) var diff: [String]

    @ObservationIgnored private(set) var version = 0
    @ObservationIgnored private(set) var payloadBytes = 0
    init(_ event: TranscriptEvent) {
        id = event.id
        kind = event.kind
        failed = event.toolFailed
        markdown = event.prepared ?? PreparedMarkdown(.parse(event.text ?? ""))
        var source = event
        source.prepared = nil
        self.event = source
        diff = event.tool?.result?.diff?.components(separatedBy: "\n") ?? []
        refreshCost()
    }

    func update(_ event: TranscriptEvent) {
        version += 1
        if self.event.text != event.text {
            markdown = event.prepared ?? PreparedMarkdown(document.updating(from: self.event.text ?? "", to: event.text ?? ""))
        }
        if self.event.tool?.result?.diff != event.tool?.result?.diff {
            diff = event.tool?.result?.diff?.components(separatedBy: "\n") ?? []
        }
        if kind != event.kind { kind = event.kind }
        if failed != event.toolFailed { failed = event.toolFailed }
        var source = event
        source.prepared = nil
        self.event = source
        refreshCost()
    }

    private func refreshCost() {
        payloadBytes = event.payloadBytes + markdown.bytes + diff.stringBytes
    }

    static func == (lhs: ChatItem, rhs: ChatItem) -> Bool {
        lhs === rhs || lhs.event.sameContent(as: rhs.event)
    }
}

final class PreparedMarkdown: Sendable {
    let document: MarkdownDocument
    let bytes: Int
    init(_ document: MarkdownDocument) {
        self.document = document
        bytes = document.blocks.blockBytes
    }
}

final class ChatPreparation: @unchecked Sendable {
    static let shared = ChatPreparation()
    private let lock = NSLock()
    static let byteLimit = 4 * 1_048_576
    private var bytes = 0
    var byteCount: Int { lock.withLock { bytes } }
    private var documents: [String: PreparedMarkdown] = [:]
    private var order: [String] = []
    func prepare(_ events: [TranscriptEvent]) -> [TranscriptEvent] {
        var result = events
        var page: [String: PreparedMarkdown] = [:]
        for index in events.indices.suffix(ChatHistory.limit) {
            guard let text = events[index].text, !text.isEmpty else { continue }
            let parsed = page[text] ?? lock.withLock { documents[text] } ?? PreparedMarkdown(.parse(text))
            result[index].prepared = parsed
            page[text] = parsed
            let cost = text.utf8.count + parsed.bytes
            guard cost <= Self.byteLimit else { continue }
            lock.withLock {
                guard documents[text] == nil else { return }
                documents[text] = parsed
                order.append(text)
                bytes += cost
                while order.count > ChatHistory.limit || bytes > Self.byteLimit {
                    let key = order.removeFirst()
                    if let removed = documents.removeValue(forKey: key) { bytes -= key.utf8.count + removed.bytes }
                }
            }
        }
        return result
    }
}

@Observable final class ChatHistory {
    static let limit = 400
    static let slack = 100
    private(set) var items: [ChatItem] = []
    private(set) var gaps: [String: Double] = [:]
    private(set) var recoveryAnchor: String?
    private(set) var needsLatest = false
    var earlierRequest: UUID?
    var canPage: Bool { before != nil || recoveryAnchor != nil }
    var earlierArguments: [String] {
        if let recoveryAnchor { return ["--around", recoveryAnchor] }
        return before.map { ["--before", $0] } ?? []
    }
    private var indices: [String: Int] = [:]
    static let deferredByteLimit = 4 * 1_048_576
    private var held: [TranscriptEvent] = []
    private(set) var deferredBytes = 0
    private var anchors: [String: String] = [:]
    private var anchorAttempt = 0
    private(set) var epoch = 0
    private(set) var layoutEpoch = 0
    private(set) var anchorEpoch = 0
    private(set) var session: String?
    static let resetWindow: TimeInterval = 30
    @ObservationIgnored var refetched = Date.distantPast
    private(set) var preparations = 0
    private(set) var expanded: Set<String> = []
    var before: String?
    private(set) var browsing = false
    private(set) var turnOutputTokens: Int?
    var pending: Int { held.count { $0.update_only != true } }
    var revision = 0
    @ObservationIgnored var scrollAnchor: String?
    @ObservationIgnored var scrollOffset: CGFloat = 0
    private(set) var launchPrompt: LaunchPrompt?
    func beginLaunch(_ text: String, binding: ConversationBinding) {
        guard !text.isEmpty, !items.contains(where: { $0.kind == "user" }) else { return }
        launchPrompt = LaunchPrompt(text: text, binding: binding)
    }
    var byteCount: Int { payloadBytes(upTo: .max) }
    func payloadBytes(upTo limit: Int) -> Int {
        var bytes = deferredBytes + stringBytes(launchPrompt?.text, launchPrompt?.binding.unitID, launchPrompt?.binding.launchID)
        for item in items {
            if bytes > limit { break }
            bytes += item.payloadBytes
        }
        return bytes
    }

    private func clearDeferred() {
        held = []
        deferredBytes = 0
    }

    private func deferEvent(_ event: TranscriptEvent) {
        if let waiting = held.firstIndex(where: { $0.id == event.id }) {
            deferredBytes -= held[waiting].payloadBytes
            let updateOnly = held[waiting].update_only
            held[waiting] = event
            held[waiting].update_only = updateOnly
        } else {
            held.append(event)
        }
        deferredBytes += event.payloadBytes
    }

    private func trimDeferred() {
        var dropped = 0
        while held.count - dropped > Self.limit || deferredBytes > Self.deferredByteLimit {
            deferredBytes -= held[dropped].payloadBytes
            dropped += 1
        }
        if dropped > 0 {
            held.removeFirst(dropped)
            needsLatest = true
        }
    }

    private func overlapsTail(_ events: [TranscriptEvent]) -> Bool {
        let retained = items.map(\.id) + held.filter { $0.update_only != true }.map(\.id)
        guard let first = events.first, let start = retained.firstIndex(of: first.id) else { return false }
        return events.lazy.map(\.id).starts(with: retained[start...])
    }

    func receive(_ events: [TranscriptEvent]) {
        if let latest = events.last { turnOutputTokens = latest.turn_output_tokens }
        apply(events)
    }

    func reconcile(_ page: TranscriptPage) {
        guard page.unavailableMessage == nil, let events = page.events else { return }
        turnOutputTokens = page.turn_output_tokens
        if !items.isEmpty, session == page.session_id, browsing {
            if !overlapsTail(events) { needsLatest = true }
            apply(events)
            learn(page)
        } else {
            let anchor = browsing ? scrollAnchor : nil
            let prefix = anchor.flatMap { indices[ToolRun.event($0)] }.map { items[...$0].map { ($0, $0.version) } } ?? []
            let pageable = canPage
            replace(page)
            if let anchor, let index = indices[ToolRun.event(anchor)] {
                browsing = true
                scrollAnchor = anchor
                if canPage != pageable || !items[...index].elementsEqual(prefix, by: { $0 === $1.0 && $0.version == $1.1 }) {
                    anchorEpoch = epoch
                }
            }
        }
    }

    func reset() {
        items = []; indices = [:]; clearDeferred(); anchors = [:]; anchorAttempt = 0; expanded = []
        scrollAnchor = nil; recoveryAnchor = nil; needsLatest = false; gaps = [:]
        before = nil; turnOutputTokens = nil; resume(); revision += 1; epoch += 1; session = nil
    }

    func browse() { browsing = true }

    func resume() { earlierRequest = nil; browsing = false }

    func follow() {
        guard !needsLatest else { return }
        let waiting = held.filter { $0.update_only != true }
        guard browsing || !waiting.isEmpty else { return }
        resume()
        held.removeAll { $0.update_only != true }
        deferredBytes = held.reduce(0) { $0 + $1.payloadBytes }
        if !waiting.isEmpty { apply(waiting) }
        let count = items.count
        trim(force: true)
        if items.count != count { reindex() }
        revision += 1
    }

    func toggle(_ id: String, revealing event: String? = nil) {
        let change = disclosure(id, revealing: event)
        if change.open { expanded.subtract(change.keys) } else { expanded.formUnion(change.keys) }
    }

    func retains(_ item: ChatItem) -> Bool {
        guard let index = indices[item.id] else { return false }
        return items[index] === item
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
            guard processed.insert(raw.id).inserted, var event = latest[raw.id] else { continue }
            if raw.update_only != true { event.update_only = nil }
            if earlier, let index = held.firstIndex(where: { $0.id == event.id }) {
                let completion = held.remove(at: index)
                deferredBytes -= completion.payloadBytes
                if completion.isNewer(thanPaged: event) { event = completion; event.update_only = nil }
            }
            if let index = indices[event.id] {
                if earlier {
                    additions.append(items[index])
                    changed = true
                    if items[index].event.isNewer(thanPaged: event) { continue }
                }
                if !items[index].event.sameContent(as: event) { rhythmChanged = rhythmChanged || items[index].kind != event.kind; items[index].update(event); preparations += 1; changed = true }
            } else if !earlier && (browsing || event.update_only == true) {
                deferEvent(event)
            } else {
                additions.append(ChatItem(event)); preparations += 1; changed = true
            }
        }
        trimDeferred()
        guard changed else { return }
        let count = items.count
        if !additions.isEmpty {
            if earlier { items = additions + items.filter { !processed.contains($0.id) } }
            else { items.append(contentsOf: additions) }
        }
        if earlier && items.count > Self.limit + Self.slack {
            if let key = openRunKey(at: Self.limit + Self.slack - 1) { expanded.insert(key) }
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
        scrollAnchor = nil; recoveryAnchor = nil; needsLatest = false
        reindex()
        expanded = expanded.filter { indices[ToolRun.event($0)] != nil }
        anchors = [:]; anchorAttempt = 0; epoch += 1; session = page.session_id
        if !seen.isEmpty && seen.isDisjoint(with: cached.keys) { layoutEpoch = epoch }
        learn(page)
        before = page.before; turnOutputTokens = page.turn_output_tokens
        if (page.events?.count ?? 0) > Self.limit { before = nil; recoveryAnchor = items.first?.id }
        resume(); clearDeferred(); revision += 1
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
        if let key = openRunKey(at: count) { expanded.insert(key) }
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
        expanded = expanded.filter { indices[ToolRun.event($0)] != nil }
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

struct InactiveChatCache {
    static let byteLimit = 16 * 1_048_576
    private var entries: [(key: String, history: ChatHistory, bytes: Int)] = []
    var byteCount: Int { entries.reduce(0) { $0 + $1.bytes } }

    mutating func take(_ key: String) -> ChatHistory? {
        guard let index = entries.firstIndex(where: { $0.key == key }) else { return nil }
        return entries.remove(at: index).history
    }

    mutating func retain(_ history: ChatHistory, for key: String) {
        entries.removeAll { $0.key == key }
        guard !history.items.isEmpty || history.launchPrompt != nil else { return }
        let bytes = history.payloadBytes(upTo: Self.byteLimit)
        guard bytes <= Self.byteLimit else { return }
        entries.append((key, history, bytes))
        while entries.count > 8 || byteCount > Self.byteLimit || entries.reduce(0, { $0 + $1.history.items.count }) > 3200 {
            entries.removeFirst()
        }
    }
}
