import Foundation

@MainActor
public final class SessionDetailState {
    public enum Position: Equatable { case latest, message(String) }

    public let owner = UUID()
    private let store: MobileStore
    private let target: UnitReference
    private var prefersChat = true
    private var scrolling = false
    private var firstVisible: String?
    private var atBottom = true

    public init(store: MobileStore, target: UnitReference) {
        self.store = store
        self.target = target
    }

    private var selected: Bool { store.selectedOutputOwner == owner && store.selectedUnit == target }
    public var supportsChat: Bool { store.capabilities.contains(.transcript) && store.unit(target)?.isCommand == false }
    public var timeline: ConversationTimeline? {
        selected && store.timelineTarget == target ? store.timeline : nil
    }
    public var loading: Bool { timeline == nil ? store.loadingOutputs.contains(target) : store.loadingTimeline }
    public var available: Bool { selected && store.isLive(target) }
    public var issue: MobileError? { timeline == nil ? store.outputErrors[target] : store.timelineError }
    public var working: String? {
        guard available, let unit = store.unit(target),
              ["working", "running", "starting", "refreshing"].contains(unit.activity ?? "") else { return nil }
        return unit.activityLabel + (unit.reason.map { " · " + $0 } ?? "")
    }

    public var position: Position? {
        guard let timeline, !timeline.events.isEmpty else { return nil }
        return timeline.anchor.map(Position.message) ?? .latest
    }

    public var latestLabel: String? {
        guard let timeline, timeline.browsing || timeline.needsLatest else { return nil }
        return timeline.pendingCount > 0 ? "Latest · \(timeline.pendingCount) new" : "Jump to latest"
    }

    public var lastReply: String? {
        guard let timeline, !timeline.needsLatest, timeline.pendingCount == 0,
              let event = timeline.events.last(where: { $0.kind == "assistant" }),
              event.truncated != true, let text = event.text, !text.isEmpty else { return nil }
        return text
    }

    public func open() { _ = store.beginSelection(target, owner: owner, timeline: prefersChat) }
    public func close() {
        scrolling = false
        firstVisible = nil
        store.unselectUnit(target, owner: owner)
    }

    public func switchMode() {
        guard selected, supportsChat else { return }
        prefersChat = timeline == nil
        open()
    }

    public func refresh() async {
        guard selected else { return }
        if store.unit(target)?.isCommand == true { await store.refresh(); return }
        guard let ticket = store.refreshSelection(scheduled: false) else { return }
        await store.reads.wait(for: ticket)
    }

    public func visible(_ id: String?) {
        firstVisible = id
        trackAnchor()
    }

    public func proximity(atBottom: Bool) {
        self.atBottom = atBottom
        trackAnchor()
    }

    public func beginScroll() { scrolling = true }

    private func trackAnchor() {
        guard scrolling, !atBottom, let timeline, let id = firstVisible ?? timeline.events.first?.id,
              timeline.anchor != id else { return }
        store.browseTimeline(at: id)
    }

    public func endScroll() async {
        guard scrolling else { return }
        trackAnchor()
        scrolling = false
        if atBottom, available, timeline?.browsing == true { await store.resumeLive() }
    }

    public func earlier() async {
        guard available, let timeline, let id = firstVisible ?? timeline.anchor ?? timeline.events.first?.id else { return }
        await store.loadEarlier(anchor: id)
    }

    public func latest() async {
        guard available, timeline != nil else { return }
        await store.jumpToLatest()
    }

    public func full(_ id: String) async {
        guard available, timeline != nil else { return }
        await store.loadFullMessage(id)
    }

    public func revealMatch(_ id: String) {
        guard let timeline else { return }
        store.browseTimeline(at: id)
        if !timeline.expanded.contains(id) { toggle(id) }
    }

    public func toggle(_ id: String) {
        guard timeline != nil else { return }
        store.transcripts.timeline.toggle(id)
    }
}

extension ChatTurn {
    public var heading: String {
        switch kind {
        case .human: "You"
        case .agent: "Assistant"
        case .thinking: "Thinking"
        case .notice: "Notice"
        case .unknown(let name): name ?? "Event"
        case .tool(let tool):
            switch tool.phase {
            case .request: "\(tool.title) · Running"
            case .result: "\(tool.title) · Completed"
            case .error: "\(tool.title) · Failed"
            case .unknown: tool.title
            }
        }
    }

    public var collapsible: Bool {
        switch kind {
        case .thinking, .tool: true
        default: false
        }
    }
}
