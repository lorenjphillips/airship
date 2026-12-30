import Foundation

struct TerminalAttachment: Equatable {
    let target: TermTarget
    let selector: String
    let process: String
    var key: String { target.id }
    var arguments: [String] { ["attach", selector] + (target.isShell ? ["--shell"] : []) + ["--host", target.host] }

    init(target: TermTarget, unit: Unit? = nil) {
        self.target = target
        selector = target.isPane ? target.target : unit?.commandTarget ?? target.target
        process = Self.processIdentity(unit)
    }

    static func processIdentity(_ unit: Unit?) -> String {
        guard let unit else { return "unmanaged" }
        return (unit.unit_id ?? unit.displayName) + "|" + (unit.launch_id ?? "\(unit.runtime ?? "")|\(unit.started ?? 0)")
    }

    func command(cli: String, exitMarker: String) -> String {
        "/bin/sh -c " + Shell.q(Shell.join([cli] + arguments) + "; echo ended > " + Shell.q(exitMarker))
    }
}

struct TerminalReconnect: Equatable {
    static let delays: [TimeInterval] = [0.3, 2, 6]
    static let settled: TimeInterval = 10
    private(set) var attempts = 0
    var retry: TerminalRetry?

    mutating func next(lifetime: TimeInterval) -> TimeInterval? {
        if lifetime >= Self.settled { attempts = 0 }
        guard attempts < Self.delays.count else { return nil }
        attempts += 1
        return Self.delays[attempts - 1]
    }

    mutating func reset() { self = TerminalReconnect() }
}

struct TerminalRetry: Equatable {
    let process: String
    let deadline: ContinuousClock.Instant

    init(attachment: TerminalAttachment, current: Unit?, backoff: TimeInterval, now: ContinuousClock.Instant = .now) {
        process = attachment.process
        let confirmed = current?.isAlive == true && TerminalGate.settled(current?.activity)
            && TerminalAttachment.processIdentity(current) == attachment.process
        let unmanaged = attachment.target.isPane || attachment.process == TerminalAttachment.processIdentity(nil)
        let recheck: TimeInterval = confirmed || unmanaged ? 0 : 2
        deadline = now + .seconds(max(backoff, recheck))
    }

    func pending(for process: String, at now: ContinuousClock.Instant = .now) -> Bool {
        self.process == process && now < deadline
    }
}
