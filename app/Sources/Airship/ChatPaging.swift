import Foundation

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
