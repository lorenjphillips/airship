import AppKit
import SwiftUI

enum ChatLayout {
    static func heightChange(from previous: CGFloat, to measured: CGFloat) -> CGFloat? {
        guard measured.isFinite, measured >= 0, abs(previous - measured) > 1 else { return nil }
        return measured.rounded(.up)
    }
}

enum ChatScrollRegion: Equatable {
    case unavailable, top, middle, bottom

    var awayFromBottom: Bool { self == .middle || self == .top }

    init(_ geometry: ScrollGeometry) {
        let height = geometry.contentSize.height
        let visible = geometry.visibleRect
        guard height.isFinite, height > 0, visible.height > 0, visible.minY.isFinite,
              visible.maxY.isFinite, visible.minY < height, visible.maxY > 0 else {
            self = .unavailable
            return
        }
        if height - visible.maxY < 48 { self = .bottom }
        else if visible.minY < 50 { self = .top }
        else { self = .middle }
    }
}

struct ChatRows: PreferenceKey {
    static var defaultValue: [(id: String, bounds: Anchor<CGRect>)] { [] }
    static func reduce(value: inout Value, nextValue: () -> Value) {
        value.append(contentsOf: nextValue())
    }
}

extension View {
    func chatRow(_ id: String) -> some View {
        anchorPreference(key: ChatRows.self, value: .bounds) { [(id, $0)] }
    }

    @MainActor func measureChatRows(in chat: ChatSession, scroll: ChatScroll, page: @escaping () -> Void) -> some View {
        backgroundPreferenceValue(ChatRows.self) { rows in
            GeometryReader { proxy in
                let extent = ChatExtent(proxy, rows: rows)
                ChatMeasurement(value: extent, initial: true) { [history = chat.history] _, extent, view in
                    guard history === chat.history else { return }
                    scroll.viewport = view.enclosingScrollView
                    scroll.extent = extent
                    scroll.moved(to: extent.region, history: history, page: page)
                }
            }
        }
    }
}

struct ChatExtent: Equatable {
    let region: ChatScrollRegion
    let height: CGFloat
    let short: Bool
    let visibleRows: [String]
    let first: String?
    var firstOffset: CGFloat = 0
}

extension ChatExtent {
    init(_ proxy: GeometryProxy, rows: ChatRows.Value) {
        let viewport = proxy.bounds(of: .scrollView(axis: .vertical)) ?? .zero
        let geometry = ScrollGeometry(contentOffset: viewport.origin, contentSize: proxy.size, contentInsets: EdgeInsets(), containerSize: viewport.size)
        region = ChatScrollRegion(geometry)
        height = proxy.size.height
        short = height - viewport.maxY > 12
        var visible: [String] = [], anchor: String?
        for row in rows {
            let frame = proxy[row.bounds]
            guard frame.height > 0, frame.intersects(viewport) else { continue }
            let intersection = frame.intersection(viewport).height
            let fraction = intersection / frame.height
            if fraction >= 0.000_001 { visible.append(row.id) }
            if anchor == nil, fraction >= 0.01 || intersection >= viewport.height / 2 {
                anchor = row.id
                firstOffset = frame.minY - viewport.minY
            }
        }
        visibleRows = visible
        first = anchor
    }
}

final class ChatScroll {
    private enum Top { case none, reached, awaitingRows }
    private(set) var region = ChatScrollRegion.unavailable
    private var interacting = false
    private var paged = false
    private var top = Top.none
    private(set) var pageGeneration = 0
    private var aiming: Task<Void, Never>?
    private static let corrections = 30, detours = [8, 2, 1, 4, 16, 3, 6, 32, 5, 64, 7, 128, 0]
    var extent: ChatExtent?
    weak var viewport: NSScrollView?
    var visibleRows: [String] { extent?.visibleRows ?? [] }
    private var pinned: (epoch: Int, tail: String?)?

    struct Request: Equatable {
        let history: ObjectIdentifier
        let layout: Int
        let anchorEpoch: Int
        let find: Int
        let context: String?

        @MainActor init(_ chat: ChatSession) {
            history = ObjectIdentifier(chat.history)
            layout = chat.history.layoutEpoch
            anchorEpoch = chat.history.anchorEpoch
            find = chat.find.revision
            context = chat.contextAnchor.flatMap { id in chat.history.items.contains { $0.id == id } ? id : nil }
        }
    }

    @MainActor func position(from old: Request, to new: Request, in chat: ChatSession, _ proxy: ScrollViewProxy,
                             anchor: String?, offset: CGFloat, disclosure: ChatDisclosure, follow: () -> Void) {
        let opened = old == new || old.history != new.history
        if opened || old.layout != new.layout {
            reset()
            disclosure.cancel()
        }
        if let target = new.context {
            chat.contextAnchor = nil
            show(target, in: chat, proxy, find: chat.find)
        } else if old.find != new.find, let match = chat.find.current {
            chat.history.browse()
            show(match.event, in: chat, proxy, find: chat.find)
        } else if opened || old.anchorEpoch != new.anchorEpoch, chat.contextAnchor == nil, chat.history.browsing, let anchor {
            show(anchor, in: chat, proxy, find: chat.find, restoring: offset)
        } else if opened { follow() }
    }

    @MainActor private func hasVisibleRows(in chat: ChatSession) -> Bool {
        visibleRows.contains { chat.rowID($0) == $0 }
    }

    @MainActor private func aim(in chat: ChatSession, row: String? = nil, revision: Bool = false, detour: @escaping @MainActor (Int) -> Void,
                                current: @escaping @MainActor () -> Bool,
                                reveal: (@MainActor () -> Bool)? = nil, _ scroll: @escaping @MainActor (Bool) -> Void) {
        aiming?.cancel()
        let toBottom = row == nil
        let target = (epoch: chat.history.epoch, tail: chat.history.items.last?.id)
        let continuing = revision && pinned?.epoch == target.epoch && hasVisibleRows(in: chat)
        let startAtRow = toBottom && (!continuing || pinned?.tail != target.tail)
        if !continuing { pinned = nil }
        aiming = Task { @MainActor [weak self] in
            guard !Task.isCancelled, current() else { return }
            var height = self?.extent?.height
            if !continuing || startAtRow || self?.extent?.short == true { scroll(startAtRow) }
            var detours = 0, away = false, returned = false
            for _ in 0..<Self.corrections {
                do { try await Task.sleep(for: .milliseconds(16)) } catch { return }
                guard !Task.isCancelled, let self else { return }
                guard current() else {
                    if away && !toBottom { scroll(true) }
                    return
                }
                let blank = !self.hasVisibleRows(in: chat)
                let short = toBottom && (self.extent?.short ?? self.region.awayFromBottom)
                if toBottom && !away && !returned && !blank && !short && self.extent?.region == .bottom {
                    self.pinned = target
                    if continuing && detours == 0 { return }
                }
                let missed = !away && !returned && row.map { !self.visibleRows.contains(chat.rowID($0)) } == true
                if blank || missed, detours < Self.detours.count {
                    self.pinned = nil
                    detours += 1
                    away = true
                    detour(Self.detours[detours - 1])
                } else if !away, !returned, !blank, reveal?() == true {
                    height = self.extent?.height
                } else if away || returned || short || (!toBottom && self.extent?.height != height) {
                    let toRow = detours > 0 && (away || returned || blank || !short)
                    returned = away
                    away = false
                    height = self.extent?.height
                    scroll(toRow)
                }
            }
            if away && (!toBottom || current()) { scroll(true) }
        }
    }

    @MainActor func show(_ id: String, in chat: ChatSession, _ proxy: ScrollViewProxy, find: ConversationFind? = nil, restoring offset: CGFloat? = nil) {
        cancelPageRestore()
        let match = find?.current, query = find?.query
        let searching = find?.open == true && match?.event == id
        let revealLine = searching && match.map { $0.field != .message || $0.range.location > 0 } == true
        aim(in: chat, row: id, detour: { Self.detour($0, from: id, in: chat, proxy) }, current: {
            !searching || (find?.open == true && find?.current == match && find?.query == query)
        }, reveal: { [weak self] in
            if let offset, let extent = self?.extent {
                guard extent.first == chat.rowID(id) else { proxy.scrollTo(chat.rowID(id), anchor: .top); return true }
                let delta = extent.firstOffset - offset
                if abs(delta) <= 1 { return true }
                if !revealLine, let viewport = self?.viewport {
                    let clip = viewport.contentView
                    let target = clip.constrainBoundsRect(clip.bounds.offsetBy(dx: 0, dy: delta))
                    if abs(target.minY - clip.bounds.minY) > 0.5 {
                        clip.scroll(to: target.origin)
                        viewport.reflectScrolledClipView(clip)
                    }
                    return true
                }
            }
            guard revealLine, let find, let match, let query,
                  let text = find.activeText, text.window != nil, let rect = text.lineRect(for: match, query: query) else { return false }
            if text.visibleRect.contains(rect) { return true }
            return Self.reveal(rect, in: text)
        }) { [weak self] _ in
            if offset == nil || self?.extent?.first != chat.rowID(id) { proxy.scrollTo(chat.rowID(id), anchor: .top) }
        }
    }

    @MainActor func updateFind(in chat: ChatSession) -> String? {
        let prior = chat.revealed
        chat.find.update(chat.history.items)
        guard let prior, let match = chat.revealed, match != prior, chat.history.browsing,
              visibleRows.contains(where: { $0 == prior || chat.history.rowID($0, revealing: prior) == $0 && chat.rowID($0) != $0 }) else { return nil }
        return match
    }

    @MainActor private static func reveal(_ rect: NSRect, in text: MessageTextView) -> Bool {
        var parent = text.superview
        var placed = false
        while let view = parent {
            parent = view.superview
            guard let scroll = view as? NSScrollView else { continue }
            let clip = scroll.contentView, line = text.convert(rect, to: clip)
            let visible = clip.bounds
            guard visible.height > 0, line.minY.isFinite, line.maxY.isFinite else { return false }
            placed = true
            let margin = min(Space.scaled(48), max(0, (visible.height - line.height) / 2))
            guard line.minY < visible.minY - 0.5 || line.maxY > visible.maxY - margin + 0.5 else { continue }
            var target = visible
            target.origin.y = line.minY - max(0, (visible.height - line.height) / 2)
            let origin = clip.constrainBoundsRect(target).origin
            guard abs(origin.y - visible.minY) > 0.5 else { continue }
            clip.scroll(to: origin)
            scroll.reflectScrolledClipView(clip)
        }
        return placed
    }

    @MainActor func follow(_ transcript: String, in chat: ChatSession, _ proxy: ScrollViewProxy, revision: Bool, while following: @escaping @MainActor () -> Bool, lastRow: @escaping @MainActor () -> String?) {
        guard following() else { return }
        aim(in: chat, revision: revision, detour: { Self.detour($0, from: nil, in: chat, proxy) }, current: following) { toRow in
            let row = toRow ? lastRow() : nil
            proxy.scrollTo(row ?? transcript, anchor: .bottom)
        }
    }

    @MainActor private static func detour(_ rows: Int, from id: String?, in chat: ChatSession, _ proxy: ScrollViewProxy) {
        let shown = chat.rows, row = id.map(chat.rowID)
        guard shown.count > 1 else { return }
        let target = shown.firstIndex { $0.id == row } ?? shown.count - 1
        proxy.scrollTo(shown[target >= rows ? target - rows : target + rows < shown.count ? target + rows : 0].id, anchor: .top)
    }

    func cancelPageRestore() {
        pageGeneration &+= 1
        if top == .awaitingRows { top = .none }
    }

    func reset() {
        cancelPageRestore()
        aiming?.cancel()
        pinned = nil
        region = .unavailable
        extent = nil
        viewport = nil
        top = .none
        interacting = false
        paged = false
    }

    func phase(_ phase: ScrollPhase, at current: ChatScrollRegion, history: ChatHistory, context: Bool, page: () -> Void) {
        switch phase {
        case .interacting:
            cancelPageRestore()
            aiming?.cancel()
            pinned = nil
            if !interacting {
                interacting = true
                paged = false
                moved(to: current, history: history, page: page)
            }
        case .decelerating:
            moved(to: current, history: history, page: page)
        case .idle:
            moved(to: current, history: history, page: page)
            let shouldFollow = interacting && !paged && current == .bottom && !context && history.browsing
            interacting = false
            if top != .awaitingRows || current != .top { top = .none }
            if shouldFollow { history.follow() }
        default:
            if phase == .tracking { cancelPageRestore() }
            interacting = false
            top = .none
        }
    }

    func moved(to current: ChatScrollRegion, history: ChatHistory, page: () -> Void) {
        guard current != .unavailable else { return }
        if current != region {
            if interacting && paged { cancelPageRestore() }
            top = current == .top && region != .unavailable ? .reached : .none
            region = current
        }
        let reading = interacting && !paged && current.awayFromBottom
        if reading && !history.browsing { history.browse() }
        if reading && top == .reached { top = .awaitingRows }
        guard history.browsing, let extent, extent.region == current, let first = extent.first else { return }
        history.scrollAnchor = first
        history.scrollOffset = extent.firstOffset
        guard top == .awaitingRows else { return }
        top = .none
        if history.canPage {
            paged = true
            page()
        }
    }
}

struct ChatMeasurement<Value: Equatable>: NSViewRepresentable {
    let value: Value
    var initial = false
    let action: (Value, Value, NSView) -> Void

    @MainActor final class Coordinator {
        var previous: Value?
        var pending: ChatMeasurement?
    }

    func makeCoordinator() -> Coordinator {
        let coordinator = Coordinator()
        if !initial { coordinator.previous = value }
        return coordinator
    }

    func makeNSView(context: Context) -> NSView { NSView() }
    func sizeThatFits(_ proposal: ProposedViewSize, nsView: NSView, context: Context) -> CGSize? { .zero }

    func updateNSView(_ view: NSView, context: Context) {
        let coordinator = context.coordinator
        if coordinator.pending != nil { coordinator.pending = self; return }
        guard coordinator.previous != value else { return }
        coordinator.pending = self
        Task { @MainActor [weak coordinator, weak view] in
            guard let coordinator, let view, let next = coordinator.pending else { return }
            coordinator.pending = nil
            guard coordinator.previous != next.value else { return }
            let previous = coordinator.previous ?? next.value
            coordinator.previous = next.value
            next.action(previous, next.value, view)
        }
    }

    static func dismantleNSView(_ view: NSView, coordinator: Coordinator) {
        coordinator.pending = nil
    }
}

struct ChatScrollView<Content: View>: View {
    let epoch: Int
    @ViewBuilder var content: () -> Content
    var body: some View {
        VStack(spacing: 0) {
            ScrollView { content() }.id(epoch)
        }
    }
}

struct ChatRevisionObserver: View {
    private struct Change: Equatable {
        let revision: Int
        let inputs: [ConversationInput]
        let notice: String?
        let viewport: CGSize
    }

    let history: ChatHistory
    let inputs: [ConversationInput]
    let notice: String?
    let action: (Bool, Bool) -> Void
    var body: some View {
        GeometryReader { viewport in
            let change = Change(revision: history.revision, inputs: inputs, notice: notice, viewport: viewport.size)
            ChatMeasurement(value: change) { previous, next, _ in
                let revised = previous.revision != next.revision
                if revised || (next.viewport.width > 0 && next.viewport.height > 0) {
                    action(revised, previous.viewport != next.viewport)
                }
            }
        }
    }
}
