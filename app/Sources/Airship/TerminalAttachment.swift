import Foundation

struct TerminalAttachment: Equatable {
    let target: TermTarget
    let selector: String
    let process: String
    let generation: Int
    var id: String { target.id + "|" + process + "|" + String(generation) }
    var arguments: [String] { AttachPlan.arguments(for: TermTarget(host: target.host, target: selector, title: target.title, isShell: target.isShell)) }

    init(target: TermTarget, unit: Unit? = nil, generation: Int) {
        self.target = target
        selector = target.isPane ? target.target : unit?.commandTarget ?? target.target
        process = Self.processIdentity(unit)
        self.generation = generation
    }

    static func processIdentity(_ unit: Unit?) -> String {
        guard let unit else { return "unmanaged" }
        return (unit.unit_id ?? unit.displayName) + "|" + (unit.launch_id ?? "\(unit.runtime ?? "")|\(unit.started ?? 0)")
    }
}

@MainActor final class TerminalAttachmentReader {
    private var token: UUID?
    private var task: Task<Envelope, Never>?
    private var release: (() -> Void)?

    func begin(release: @escaping () -> Void = {}) -> UUID {
        cancel()
        let next = UUID()
        token = next
        self.release = release
        return next
    }

    func owns(_ value: UUID) -> Bool { token == value }

    @discardableResult func cancelRead() -> Bool {
        guard let pending = task else { return false }
        task = nil; pending.cancel()
        return true
    }

    func read(_ attachment: TerminalAttachment, token value: UUID, runner: any CLIRunner) async -> Envelope? {
        guard owns(value), !Task.isCancelled else { return nil }
        let pending = Task { await runner.run(attachment.arguments, host: attachment.target.host) }
        task = pending
        let result = await withTaskCancellationHandler(operation: { await pending.value }, onCancel: { pending.cancel() })
        guard owns(value), !Task.isCancelled, !pending.isCancelled else { return nil }
        task = nil
        return result
    }

    func cancel(_ expected: UUID? = nil) {
        if let expected, token != expected { return }
        token = nil
        task?.cancel(); task = nil
        let previous = release; release = nil
        previous?()
    }
}
