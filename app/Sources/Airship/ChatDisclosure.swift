import Foundation

@MainActor final class ChatDisclosure {
    private weak var pinned: ChatHistory?
    private var timer: Task<Void, Never>?

    func follows(_ history: ChatHistory) -> Bool {
        pinned !== history && !history.browsing
    }

    func cancel() {
        timer?.cancel()
        timer = nil
        pinned = nil
    }

    @discardableResult
    func toggle(_ id: String, chat: ChatSession, scroll: ChatScroll, delay: Duration = .milliseconds(350)) -> Task<Void, Never> {
        cancel()
        let history = chat.history
        pinned = history
        history.toggle(id, revealing: chat.revealed)
        let task = Task { [weak self, weak chat, weak history] in
            do { try await Task.sleep(for: delay) } catch { return }
            guard !Task.isCancelled, let self else { return }
            timer = nil
            pinned = nil
            guard let chat, let history, chat.history === history, chat.contextSession == nil else { return }
            if scroll.region.awayFromBottom { history.browse() }
        }
        timer = task
        return task
    }
}
