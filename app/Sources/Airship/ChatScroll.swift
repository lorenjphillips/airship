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

final class ChatScroll {
    private(set) var region = ChatScrollRegion.unavailable
    private var interacting = false
    private var paged = false
    private var pendingTop = false
    private var aiming: Task<Void, Never>?
    private static let corrections = 8
    var contentHeight: CGFloat = 0

    @MainActor func aim(_ scroll: @escaping @MainActor () -> Void) {
        aiming?.cancel()
        var height = contentHeight
        scroll()
        aiming = Task { @MainActor [weak self] in
            for _ in 0..<Self.corrections {
                do { try await Task.sleep(for: .milliseconds(16)) } catch { return }
                guard let self, self.contentHeight != height else { return }
                height = self.contentHeight
                scroll()
            }
        }
    }

    func reset() {
        aiming?.cancel()
        region = .unavailable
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
