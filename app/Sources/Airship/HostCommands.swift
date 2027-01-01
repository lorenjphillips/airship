import Foundation

@MainActor final class HostCommands: CLIRunner {
    nonisolated let path: String?
    private let runner: any CLIRunner
    private weak var store: AirshipStore?

    init(_ runner: any CLIRunner, store: AirshipStore) {
        self.runner = runner
        self.store = store
        path = runner.path
    }

    private func refusal(_ args: [String], host: String?) -> Envelope? {
        guard !CLIArgs.readCommand(args), let target = CLIArgs.destination(args, host: host) else { return nil }
        guard let store else { return .local("cancelled", "Command cancelled before launch") }
        if target == "all", [["accounts", "add"], ["accounts", "sign-out"], ["runtimes", "sign-in"]].contains(Array(args.prefix(2))),
           !args.contains("--force"), !args.contains("--attempt"), CLIArgs.code(in: args) == nil,
           !store.accountHosts.isEmpty, store.accountHosts.allSatisfy(store.canMutate) { return nil }
        guard let message = store.mutationBlock(target) else { return nil }
        return .local("host_not_ready", message, hint: "Recheck the machine and try again.")
    }

    func readProjects() async -> CommandEnvelope<ProjectsData> { await runner.readProjects() }

    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        if let error = refusal(args, host: host) { return error }
        return await runner.run(args, host: host, timeout: timeout)
    }

    func runInput(_ args: [String], host: String?, input: String) async -> Envelope {
        if let error = refusal(args, host: host) { return error }
        return await runner.runInput(args, host: host, input: input)
    }

    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope {
        if let error = refusal(args, host: host) { return error }
        return runner.spawnDetached(args, host: host, log: log)
    }
}
