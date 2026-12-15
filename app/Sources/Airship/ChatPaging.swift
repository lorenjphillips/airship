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

    func reset() {
        region = .unavailable
        interacting = false
        paged = false
    }

    func phase(_ phase: ScrollPhase, at current: ChatScrollRegion, history: ChatHistory, context: Bool, page: () -> Void) {
        switch phase {
        case .interacting:
            if !interacting {
                interacting = true
                paged = false
                region = current
                if current.awayFromBottom && !history.browsing { history.browse() }
            }
        case .decelerating:
            moved(to: current, history: history, page: page)
        case .idle:
            moved(to: current, history: history, page: page)
            let shouldFollow = interacting && !paged && current == .bottom && !context && history.browsing
            interacting = false
            region = current
            if shouldFollow { history.follow() }
        default:
            interacting = false
        }
    }

    func moved(to current: ChatScrollRegion, history: ChatHistory, page: () -> Void) {
        guard current != .unavailable, current != region else { return }
        let previous = region
        region = current
        guard interacting, !paged, current.awayFromBottom else { return }
        if !history.browsing { history.browse() }
        if current == .top, previous != .unavailable, history.canPage {
            paged = true
            page()
        }
    }
}

@MainActor extension ChatSession {
    func refreshAnchor(_ target: TermTarget, store: AirshipStore) {
        guard history.wantsAnchor, !store.mock, contextSession == nil else { return }
        history.anchorRequested()
        let history = history
        let epoch = history.epoch, session = history.session
        let args = ["transcript", requestTarget(target, store: store), "--tail", String(ChatHistory.limit)] + (session.map { ["--session", $0] } ?? [])
        Task {
            let result = await store.cli.run(args, host: target.host)
            guard self.history === history, history.epoch == epoch, result.succeeded, let page = result.data(as: TranscriptPage.self),
                  page.reason == nil, page.session_id == nil || session == nil || page.session_id == session else { return }
            history.anchor(page)
        }
    }
}
