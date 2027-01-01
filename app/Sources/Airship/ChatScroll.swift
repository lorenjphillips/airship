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
}

struct ChatExtent: Equatable {
    let region: ChatScrollRegion
    let height: CGFloat
    let short: Bool
    let hasVisibleRows: Bool
    let first: String?

    init(_ proxy: GeometryProxy, rows: ChatRows.Value) {
        let viewport = proxy.bounds(of: .scrollView(axis: .vertical)) ?? .zero
        let geometry = ScrollGeometry(contentOffset: viewport.origin, contentSize: proxy.size, contentInsets: EdgeInsets(), containerSize: viewport.size)
        region = ChatScrollRegion(geometry)
        height = proxy.size.height
        short = height - viewport.maxY > 12
        var visible = false, anchor: String?
        for row in rows {
            let frame = proxy[row.bounds]
            guard frame.height > 0, frame.intersects(viewport) else { continue }
            let fraction = frame.intersection(viewport).height / frame.height
            if fraction >= 0.000_001 { visible = true }
            if fraction >= 0.01 { anchor = row.id; break }
        }
        hasVisibleRows = visible
        first = anchor
    }
}

final class ChatScroll {
    private(set) var region = ChatScrollRegion.unavailable
    private var interacting = false
    private var paged = false
    private var pendingTop = false
    private var aiming: Task<Void, Never>?
    private static let corrections = 30, detours = [8, 2, 1, 4, 16, 3, 6, 32, 5, 64, 7, 128, 0]
    var extent: ChatExtent?
    private var hasVisibleRows: Bool { extent?.hasVisibleRows == true }
    private var pinned: Bool { hasVisibleRows && extent?.region == .bottom && extent?.short == false }
    private var pinnedEpoch: Int?
    private var previousTail: String?

    @MainActor private func aim(bottomEpoch: Int? = nil, revision: Bool = false, detour: @escaping @MainActor (Int) -> Void,
                                current: @escaping @MainActor () -> Bool,
                                reveal: (@MainActor () -> Bool)? = nil, _ scroll: @escaping @MainActor (Bool) -> Void) {
        aiming?.cancel()
        let toBottom = bottomEpoch != nil
        let continuing = revision && pinnedEpoch == bottomEpoch && hasVisibleRows
        if !continuing { pinnedEpoch = nil }
        aiming = Task { @MainActor [weak self] in
            guard !Task.isCancelled, current() else { return }
            var height = self?.extent?.height
            var requested = continuing && self?.extent?.short == true
            if !continuing { scroll(toBottom) }
            else if requested { scroll(false) }
            var detours = 0, away = false, returned = false
            for _ in 0..<Self.corrections {
                do { try await Task.sleep(for: .milliseconds(16)) } catch { return }
                guard let self else { return }
                guard current() else {
                    if away && !toBottom { scroll(true) }
                    return
                }
                if toBottom && !away && !returned && self.pinned {
                    self.pinnedEpoch = bottomEpoch
                    if continuing && detours == 0 { return }
                }
                let blank = !self.hasVisibleRows, short = toBottom && (self.extent?.short ?? self.region.awayFromBottom)
                if blank, detours < Self.detours.count {
                    self.pinnedEpoch = nil
                    detours += 1
                    away = true
                    detour(Self.detours[detours - 1])
                } else if continuing && detours == 0 {
                    if requested { return }
                    if short { requested = true; scroll(false) }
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

    @MainActor func show(_ id: String, in history: ChatHistory, _ proxy: ScrollViewProxy, find: ConversationFind? = nil) {
        let match = find?.current, query = find?.query
        let searching = find?.open == true && match?.event == id
        aim(detour: { Self.detour($0, from: id, in: history, proxy) }, current: {
            !searching || (find?.open == true && find?.current == match && find?.query == query)
        }, reveal: {
            guard searching, let find, let match, let query, match.field != .message || match.range.location > 0,
                  let text = find.activeText, text.window != nil, let rect = text.lineRect(for: match, query: query) else { return false }
            if text.visibleRect.contains(rect) { return true }
            return Self.reveal(rect, in: text)
        }) { _ in proxy.scrollTo(id, anchor: .top) }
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

    @MainActor func follow(_ transcript: String, in history: ChatHistory, _ proxy: ScrollViewProxy, revision: Bool, while following: @escaping @MainActor () -> Bool, lastRow: @escaping @MainActor () -> String?) {
        guard following() else { return }
        let tail = history.items.last?.id
        let appended = revision && pinnedEpoch == history.epoch && tail != previousTail
        previousTail = tail
        aim(bottomEpoch: history.epoch, revision: revision, detour: { Self.detour($0, from: nil, in: history, proxy) }, current: following) { toRow in
            let row = toRow || appended ? lastRow() : nil
            proxy.scrollTo(row ?? transcript, anchor: .bottom)
        }
    }

    @MainActor private static func detour(_ rows: Int, from id: String?, in history: ChatHistory, _ proxy: ScrollViewProxy) {
        let items = history.items
        guard items.count > 1 else { return }
        let target = items.firstIndex { $0.id == id } ?? items.count - 1
        proxy.scrollTo(items[target >= rows ? target - rows : target + rows < items.count ? target + rows : 0].id, anchor: .top)
    }

    func reset() {
        aiming?.cancel()
        pinnedEpoch = nil
        previousTail = nil
        region = .unavailable
        extent = nil
        pendingTop = false
        interacting = false
        paged = false
    }

    func phase(_ phase: ScrollPhase, at current: ChatScrollRegion, history: ChatHistory, context: Bool, page: () -> Void) {
        switch phase {
        case .interacting:
            aiming?.cancel()
            pinnedEpoch = nil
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
            pendingTop = false
            if shouldFollow { history.follow() }
        default:
            interacting = false
            pendingTop = false
        }
    }

    func moved(to current: ChatScrollRegion, history: ChatHistory, page: () -> Void) {
        guard current != .unavailable else { return }
        if current != region {
            pendingTop = current == .top && region != .unavailable
            region = current
        }
        guard interacting, !paged, current.awayFromBottom else { return }
        if !history.browsing { history.browse() }
        guard pendingTop else { return }
        pendingTop = false
        if history.canPage {
            paged = true
            page()
        }
    }
}

struct ChatMeasurement<Value: Equatable>: NSViewRepresentable {
    let value: Value
    var initial = false
    let action: (Value, Value) -> Void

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
        Task { @MainActor [weak coordinator] in
            guard let coordinator, let next = coordinator.pending else { return }
            coordinator.pending = nil
            guard coordinator.previous != next.value else { return }
            let previous = coordinator.previous ?? next.value
            coordinator.previous = next.value
            next.action(previous, next.value)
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
            ChatMeasurement(value: change) { previous, next in
                let revised = previous.revision != next.revision
                if revised || (next.viewport.width > 0 && next.viewport.height > 0) {
                    action(revised, previous.viewport != next.viewport)
                }
            }
        }
    }
}
