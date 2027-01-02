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
        let browsing = chat.history.browsing
        return backgroundPreferenceValue(ChatRows.self) { rows in
            GeometryReader { proxy in
                let extent = ChatExtent(proxy, rows: rows, disjointPage: chat.history.disjointPage, history: browsing ? chat.history : nil, revealed: chat.revealed)
                ChatMeasurement(value: extent, initial: true) { [history = chat.history] view, _, extent in
                    guard history === chat.history else { return }
                    if history.browsing, extent.place?.epoch == history.epoch {
                        scroll.hold(extent, in: view.enclosingScrollView)
                    }
                    scroll.extent = extent
                    scroll.moved(to: extent.region, history: history, page: page)
                    if extent.disjointPage == history.disjointPage {
                        scroll.pageLayout?.finish()
                        scroll.pageLayout = nil
                    }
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
    var disjointPage = 0
    var place: ChatPlace?
}

struct ChatPlace: Equatable {
    let epoch: Int
    let revision: Int
    let expanded: Set<String>
    let revealed: String?
    let viewport: CGRect
    let tops: [String: CGFloat]
    let lead: String?
    let held: String?

    init(_ rows: [(id: String, frame: CGRect)], viewport: CGRect, history: ChatHistory, revealed: String? = nil) {
        let rows = rows.sorted { $0.frame.minY < $1.frame.minY }
        epoch = history.epoch
        revision = history.revision
        expanded = history.expanded
        self.revealed = revealed
        self.viewport = viewport
        tops = Dictionary(rows.map { ($0.id, $0.frame.minY) }, uniquingKeysWith: { first, _ in first })
        lead = rows.first?.id
        held = rows.first { $0.frame.maxY - viewport.minY >= min(Space.scaled(48), $0.frame.height * 2 / 3) }?.id
    }

    func shift(to next: ChatPlace, interacting: Bool, scale: CGFloat) -> CGFloat? {
        guard epoch == next.epoch, revision != next.revision, expanded == next.expanded,
              revealed == next.revealed, viewport.size == next.viewport.size, let lead, let held, lead != held,
              let start = tops[lead], let end = tops[held], let nextStart = next.tops[lead], let nextEnd = next.tops[held] else { return nil }
        func aligned(_ value: CGFloat) -> CGFloat { (value * scale).rounded() / scale }
        let growth = aligned(nextEnd - nextStart) - aligned(end - start)
        guard growth != 0 else { return nil }
        if interacting { return growth }
        let shift = aligned(nextEnd - (end - viewport.minY)) - next.viewport.minY
        return shift == 0 ? nil : shift
    }
}

extension ChatExtent {
    init(_ proxy: GeometryProxy, rows: ChatRows.Value, disjointPage: Int, history: ChatHistory?, revealed: String?) {
        self.disjointPage = disjointPage
        let viewport = proxy.bounds(of: .scrollView(axis: .vertical)) ?? .zero
        let geometry = ScrollGeometry(contentOffset: viewport.origin, contentSize: proxy.size, contentInsets: EdgeInsets(), containerSize: viewport.size)
        region = ChatScrollRegion(geometry)
        height = proxy.size.height
        short = height - viewport.maxY > 12
        var visible: [String] = [], anchor: String?, placed: [(id: String, frame: CGRect)] = []
        for row in rows {
            let frame = proxy[row.bounds]
            guard frame.height > 0 else { continue }
            if history != nil { placed.append((row.id, frame)) }
            guard frame.intersects(viewport) else { continue }
            let fraction = frame.intersection(viewport).height / frame.height
            if fraction >= 0.000_001 { visible.append(row.id) }
            if fraction >= 0.01, anchor == nil { anchor = row.id }
        }
        visibleRows = visible
        first = anchor
        if let history { place = ChatPlace(placed, viewport: viewport, history: history, revealed: revealed) }
    }
}

final class ChatScroll {
    private enum Top { case none, reached, awaitingRows }
    private(set) var region = ChatScrollRegion.unavailable
    private var interacting = false
    private var pendingGesture = false
    private var paged = false
    private var top = Top.none
    private(set) var pageGeneration = 0
    private var aiming: Task<Void, Never>?
    fileprivate var pageLayout: AsyncStream<Void>.Continuation?
    private static let corrections = 30, detours = [8, 2, 1, 4, 16, 3, 6, 32, 5, 64, 7, 128, 0]
    var extent: ChatExtent?
    var visibleRows: [String] { extent?.visibleRows ?? [] }
    private var pinned: (epoch: Int, tail: String?)?

    func correction(to next: ChatExtent, scale: CGFloat) -> CGFloat? {
        defer { pendingGesture = false }
        guard let place = next.place else { return nil }
        return extent?.place?.shift(to: place, interacting: interacting || pendingGesture, scale: scale)
    }

    @MainActor func hold(_ next: ChatExtent, in scroll: NSScrollView?) {
        guard let clip = scroll?.contentView, let shift = correction(to: next, scale: clip.window?.backingScaleFactor ?? 1) else { return }
        var target = clip.bounds
        target.origin.y += shift
        clip.scroll(to: clip.constrainBoundsRect(target).origin)
        scroll?.reflectScrolledClipView(clip)
    }

    @MainActor private func hasVisibleRows(in chat: ChatSession) -> Bool {
        visibleRows.contains { chat.rowID($0) == $0 }
    }

    @MainActor private func aim(in chat: ChatSession, row: String? = nil, revision: Bool = false, layout: AsyncStream<Void>? = nil,
                                detour: @escaping @MainActor (Int) -> Void,
                                current: @escaping @MainActor () -> Bool,
                                reveal: (@MainActor () -> Bool)? = nil, _ scroll: @escaping @MainActor (Bool) -> Void) {
        aiming?.cancel()
        let toBottom = row == nil
        let target = (epoch: chat.history.epoch, tail: chat.history.items.last?.id)
        let continuing = revision && pinned?.epoch == target.epoch && hasVisibleRows(in: chat)
        let startAtRow = toBottom && (!continuing || pinned?.tail != target.tail)
        if !continuing { pinned = nil }
        aiming = Task { @MainActor [weak self] in
            if let layout {
                var placed = layout.makeAsyncIterator()
                _ = await placed.next()
            }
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

    @MainActor func show(_ id: String, in chat: ChatSession, _ proxy: ScrollViewProxy, find: ConversationFind? = nil, replaced: Bool = false) {
        cancelPageRestore()
        let match = find?.current, query = find?.query
        let searching = find?.open == true && match?.event == id
        let first = replaced && searching ? chat.rows.first?.id : nil
        let placement = first.map { _ in AsyncStream<Void>.makeStream() }
        aim(in: chat, row: id, layout: placement?.stream, detour: { Self.detour($0, from: id, in: chat, proxy) }, current: {
            !searching || (find?.open == true && find?.current == match && find?.query == query)
        }, reveal: {
            guard searching, let find, let match, let query, match.field != .message || match.range.location > 0,
                  let text = find.activeText, text.window != nil, let rect = text.lineRect(for: match, query: query) else { return false }
            if text.visibleRect.contains(rect) { return true }
            return Self.reveal(rect, in: text)
        }) { _ in proxy.scrollTo(chat.rowID(id), anchor: .top) }
        if let first, let placement {
            pageLayout = placement.continuation
            proxy.scrollTo(first, anchor: .center)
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
        top = .none
        interacting = false
        pendingGesture = false
        paged = false
    }

    func phase(_ phase: ScrollPhase, at current: ChatScrollRegion, offset: CGFloat? = nil, history: ChatHistory, context: Bool, page: () -> Void) {
        switch phase {
        case .interacting:
            pendingGesture = true
            cancelPageRestore()
            aiming?.cancel()
            pinned = nil
            if !interacting {
                interacting = true
                paged = false
                moved(to: current, history: history, page: page)
            }
        case .decelerating:
            pendingGesture = true
            moved(to: current, history: history, page: page)
        case .idle:
            if interacting, let offset, offset != extent?.place?.viewport.minY { pendingGesture = true }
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
    let action: (NSView, Value, Value) -> Void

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
            next.action(view, previous, next.value)
        }
    }

    static func dismantleNSView(_ view: NSView, coordinator: Coordinator) {
        coordinator.pending = nil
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
            ChatMeasurement(value: change) { _, previous, next in
                let revised = previous.revision != next.revision
                if revised || (next.viewport.width > 0 && next.viewport.height > 0) {
                    action(revised, previous.viewport != next.viewport)
                }
            }
        }
    }
}
