import Foundation
import Observation

@MainActor @Observable final class LaneDetailReader {
    private(set) var detail: JSONValue?
    private(set) var lines: [String] = []
    private(set) var failure: Envelope?
    private(set) var failedCommand: [String] = []
    private(set) var generation = 0
    private var token: UUID?
    private var task: Task<Void, Never>?

    func identity(_ target: TermTarget, unit: Unit?) -> String {
        [target.id, TerminalAttachment.processIdentity(unit), unit?.conversationBinding.identity ?? "", String(generation)].joined(separator: "|")
    }

    func invalidate() {
        cancel()
        generation += 1
        detail = nil; lines = []; failure = nil; failedCommand = []
    }

    private func cancel() {
        token = nil
        task?.cancel(); task = nil
    }

    private func owns(_ value: UUID, identity expected: String, target: TermTarget, store: AirshipStore) -> Bool {
        token == value && !Task.isCancelled && store.canMutate(target.host) && store.active && store.chatVisible && store.terminal?.id == target.id
            && store.terminalModes[target.id] != true && store.historyHit == nil
            && store.frames[target.host]?.reachable != false && store.frames[target.host]?.error == nil
            && identity(target, unit: store.unitForDisplay(target)) == expected
    }

    func open(_ target: TermTarget, unit: Unit, store: AirshipStore) async {
        let expected = identity(target, unit: unit)
        guard !Task.isCancelled, expected == identity(target, unit: store.unitForDisplay(target)) else { return }
        cancel()
        let value = UUID(); token = value
        guard owns(value, identity: expected, target: target, store: store) else { return }
        detail = nil; lines = []; failure = nil; failedCommand = []
        let pending = Task {
            repeat {
                guard self.owns(value, identity: expected, target: target, store: store) else { return }
                let args = ["show", unit.commandTarget]
                let response = await store.cli.run(args, host: target.host)
                guard self.owns(value, identity: expected, target: target, store: store) else { return }
                if let shown = response.data(as: LaneDetailResponse.self)?.unit,
                   !Self.matches(shown, expected: unit) {
                    self.failure = .local("conversation_changed", "Lane details belong to a different session", hint: "Reopen the original session from the sidebar.")
                    self.failedCommand = args
                    return
                }
                if response.succeeded { self.detail = response.data; self.failure = nil }
                else { self.failure = response; self.failedCommand = args }
                if unit.isCommand {
                    let args = ["peek", unit.commandTarget, "--lines", "200"]
                    let response = await store.cli.run(args, host: target.host)
                    guard self.owns(value, identity: expected, target: target, store: store) else { return }
                    if response.succeeded { self.lines = response.data?["lines"]?.array?.compactMap(\.string) ?? [] }
                    else { self.failure = response; self.failedCommand = args }
                }
                if unit.isFinished || store.mock || !unit.isCommand { return }
                do { try await Task.sleep(for: .seconds(2)) } catch { return }
            } while self.owns(value, identity: expected, target: target, store: store)
        }
        task = pending
        await withTaskCancellationHandler(operation: { await pending.value }, onCancel: { pending.cancel() })
        if token == value { task = nil }
    }

    private static func matches(_ received: Unit, expected: Unit) -> Bool {
        if let id = received.unit_id, id != expected.unit_id { return false }
        if let launch = received.launch_id, launch != expected.launch_id { return false }
        if let revision = received.conversation_revision, revision != expected.conversation_revision { return false }
        return true
    }
}

private struct LaneDetailResponse: Decodable { var unit: Unit? }
