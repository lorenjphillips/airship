import Foundation

@MainActor extension ChatSession {
    @discardableResult func earlier(_ target: TermTarget, store: AirshipStore) async -> Bool {
        let history = history
        guard !paging, history.canPage, store.sessionSurfaceVisible, store.terminal?.id == target.id else { return false }
        let request = UUID()
        history.earlierRequest = request
        history.browse()
        defer { if history.earlierRequest == request { history.earlierRequest = nil } }
        let options = ["--tail", "100"] + history.earlierArguments
        guard let page = await readPage(options, target: target, store: store, current: { history.earlierRequest == request }),
              page.events != nil else { return false }
        let first = history.items.first?.id
        history.prepend(page)
        failure = nil
        return history.items.first?.id != first
    }

    func full(_ item: ChatItem, target: TermTarget, store: AirshipStore) async {
        let history = history, version = item.version
        guard history.retains(item) else { return }
        let page = await readPage(["--full", item.id], target: target, store: store, allowEvent: true) {
            history.retains(item) && item.version == version
        }
        guard let event = page?.events?.first(where: { $0.id == item.id }) else { return }
        history.apply([event])
        failure = nil
    }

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
