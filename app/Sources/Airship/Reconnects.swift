import Foundation

@MainActor final class ReconnectQueue {
    static let grace: Duration = .seconds(2)
    static let spacing: Duration = .milliseconds(250)
    var sleep: (Duration) async throws -> Void = { try await Task.sleep(for: $0) }
    var reconnect: (String) -> Void = { _ in }
    private var waiting: [String] = []
    private var task: Task<Void, Never>?
    private var held = false

    func add(_ host: String, held: Bool) {
        if !waiting.contains(host) { waiting.append(host) }
        if task == nil { start(after: held ? Self.grace : nil, held: held) }
    }

    func visibleReconnected() {
        if held { start(after: Self.spacing) }
    }

    func cancel() { task?.cancel(); task = nil; waiting.removeAll(); held = false }

    private func start(after delay: Duration?, held: Bool = false) {
        task?.cancel()
        self.held = held
        task = Task { [weak self, sleep] in
            if let delay { try? await sleep(delay) }
            while !Task.isCancelled, self?.reconnectNext() == true { try? await sleep(Self.spacing) }
        }
    }

    private func reconnectNext() -> Bool {
        held = false
        guard !waiting.isEmpty else { task = nil; return false }
        reconnect(waiting.removeFirst())
        return true
    }
}

extension AirshipStore {
    func isAnswering(_ host: String) -> Bool { frames[host].map { $0.reachable != false && $0.error == nil } ?? false }

    func isConnecting(_ host: String) -> Bool {
        let host = host == "local" ? localConnectionHost : host
        guard active, !canMutate(host), frames[host]?.reachable != false, frames[host]?.error == nil else { return false }
        return [.starting, .connecting].contains(connection) || connection == .reconnecting && feedFailures == 0
    }

    func reconnectVisibleConversation() {
        guard let target = terminal, isAnswering(target.host) else { return }
        chat.reconnect(target, store: self)
    }
}
