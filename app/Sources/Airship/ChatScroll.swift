import Foundation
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

struct ChatExtent: Equatable {
    var height: CGFloat
    var short: Bool

    init(measuring geometry: ScrollGeometry) {
        height = geometry.contentSize.height
        short = height - geometry.visibleRect.maxY > 12
    }
}

final class ChatScroll {
    private(set) var region = ChatScrollRegion.unavailable
    private var interacting = false
    private var paged = false
    private var pendingTop = false
    private var aiming: Task<Void, Never>?
    private static let corrections = 30, detours = [8, 2, 32, 1, 128, 8, 2, 0], detourWait = 1
    var extent: ChatExtent?
    var visibleRows: Int?

    @MainActor private func aim(toBottom: Bool, detour: @escaping @MainActor (Int) -> Void, _ scroll: @escaping @MainActor (Bool) -> Void) {
        aiming?.cancel()
        var height = extent?.height
        aiming = Task { @MainActor [weak self] in
            var detours = 0, waited = 0, away = false, returned = false
            for _ in 0..<Self.corrections {
                do { try await Task.sleep(for: .milliseconds(16)) } catch { return }
                guard let self else { return }
                let blank = self.visibleRows == 0, short = toBottom && (self.extent?.short ?? self.region.awayFromBottom)
                if away, blank, waited < Self.detourWait {
                    waited += 1
                } else if !away, blank, detours < Self.detours.count {
                    detours += 1
                    waited = 0
                    away = true
                    detour(Self.detours[detours - 1])
                } else if away || returned || short || self.extent?.height != height {
                    let toRow = detours > 0 && (away || returned || blank || !short)
                    returned = away
                    away = false
                    height = self.extent?.height
                    scroll(toRow)
                }
            }
            if away { scroll(true) }
        }
        scroll(false)
    }

    @MainActor func show(_ id: String, in history: ChatHistory, _ proxy: ScrollViewProxy) {
        aim(toBottom: false, detour: { Self.detour($0, from: id, in: history, proxy) }) { _ in proxy.scrollTo(id, anchor: .top) }
    }

    @MainActor func follow(_ transcript: String, in history: ChatHistory, _ proxy: ScrollViewProxy, while following: @escaping @MainActor () -> Bool, lastRow: @escaping @MainActor () -> String?) {
        guard following() else { return }
        aim(toBottom: true, detour: { if following() { Self.detour($0, from: nil, in: history, proxy) } }) { toRow in
            guard following() else { return }
            let row = toRow ? lastRow() : nil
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
        region = .unavailable
        visibleRows = nil
        extent = nil
        pendingTop = false
        interacting = false
        paged = false
    }

    func phase(_ phase: ScrollPhase, at current: ChatScrollRegion, history: ChatHistory, context: Bool, page: () -> Void) {
        switch phase {
        case .interacting:
            aiming?.cancel()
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

struct ChatRevisionObserver: View {
    let history: ChatHistory
    let action: () -> Void
    var body: some View { Color.clear.onChange(of: history.revision) { _, _ in action() } }
}
