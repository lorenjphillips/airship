import Foundation
import Observation

enum AccountFanout {
    static func timeout(_ args: [String]) -> TimeInterval {
        switch args.prefix(2).joined(separator: " ") {
        case "accounts sign-out": return 130
        case "accounts ls", "runtimes sign-in-status": return CLIArgs.bulkReadTimeout
        default: return 60
        }
    }

    static func one(_ args: [String], host: String, cli: any CLIRunner) async -> Envelope {
        let reply = await cli.run(args, host: host, timeout: timeout(args))
        return reply.data?["hosts"] == nil ? reply : response(reply, host: host)
    }

    @MainActor static func run(_ args: [String], hosts: [String], cli: any CLIRunner, once: Bool = false,
                               single: (@MainActor (String) async -> Envelope)? = nil,
                               publish: @MainActor (String, Envelope) -> Void) async {
        guard !hosts.isEmpty else { return }
        let all = await cli.run(args, host: "all", timeout: timeout(args))
        guard !Task.isCancelled else { return }
        var separate = ["bad_args", "invalid_value", "single_host", "unknown_command", "host_not_ready"].contains(all.code ?? "") ? hosts : []
        if separate.isEmpty {
            let answered = (all.data?["hosts"]?.array ?? []).compactMap { $0["host"]?.string }
            for host in hosts + (once ? answered.filter { !hosts.contains($0) } : []) {
                let result = response(all, host: host)
                if !once, result.code == "bad_args" { separate.append(host) } else { publish(host, result) }
            }
        }
        await withTaskGroup(of: (String, Envelope).self) { group in
            for host in separate {
                group.addTask { @MainActor in
                    if let single { return (host, await single(host)) }
                    return (host, await one(args, host: host, cli: cli))
                }
            }
            for await (host, result) in group where !Task.isCancelled { publish(host, result) }
        }
    }

    static func response(_ all: Envelope, host: String) -> Envelope {
        guard all.succeeded || all.code == "partial" else { return all }
        let rows = all.data?["hosts"]?.array ?? all.data?["results"]?.array ?? []
        let row = rows.first { $0["host"]?.string == host }
        if let error = (all.error?.details?["hosts"]?[host] ?? row?["error"])?.decode(CLIError.self) {
            return Envelope(ok: false, host: host, error: error)
        }
        if row?["reachable"]?.bool == false { return .local("unreachable", "Machine unreachable") }
        if let row, row["ok"]?.bool != false { return .success(row["data"] ?? row) }
        if let accounts = all.data?["accounts"]?.array {
            let matches = accounts.filter { $0["host"]?.string == host }
            if !matches.isEmpty { return .success(.object(["accounts": .array(matches)])) }
        }
        return .local("incomplete", "No result for this machine", hint: "Check the machine’s Airship version and retry.")
    }
}

extension Envelope {
    var needsUpdate: Bool { ["bad_args", "unknown_command", "not_implemented", "version_skew"].contains(code ?? "") }
    var needsTerminal: Bool { code == "sign_in_unsupported" }
    var notSent: Bool { needsUpdate || ["busy", "operator_only", "unknown_account", "invalid_value", "host_not_ready", "cli_missing"].contains(code ?? "") }
    var offline: Bool { ["unreachable", "service_unavailable", "host_not_ready"].contains(code ?? "") }
}

@MainActor @Observable final class AccountMachine: Identifiable {
    let model: RuntimeSignInModel
    let catalog: LaunchCatalog
    nonisolated let id: String
    var pending = false
    var needsCompletion = false
    var addFailure: Envelope?
    var signOutResult: Envelope?
    var missed: (at: Date, result: Envelope)?

    init(_ model: RuntimeSignInModel, catalog: LaunchCatalog) {
        id = model.host
        self.model = model
        self.catalog = catalog
    }

    private var listed: RuntimeAccount? { catalog.snapshot.account(host: id, id: model.id) }
    private var checkFailure: Envelope? {
        guard let missed, model.snapshot?.active != true, model.answeredAt ?? .distantPast <= missed.at else { return nil }
        return missed.result
    }
    var error: Envelope? { addFailure ?? checkFailure ?? model.failure }
    var offline: Bool { signOutResult?.offline ?? error?.offline ?? false }
    var signedIn: Bool {
        guard !offline, error == nil, model.snapshot?.active != true else { return false }
        if needsCompletion { return model.recoveredLogin(since: nil) }
        if let state = model.snapshot { return state.signedIn == true }
        return listed?.signed_in == true
    }
    var email: String? {
        guard signedIn else { return nil }
        let value = model.snapshot?.email ?? listed?.email
        return value?.isEmpty == false ? value : nil
    }
    private var signedOut: Bool {
        if error?.code == "unknown_account" { return true }
        guard error == nil || error?.needsTerminal == true else { return false }
        return model.snapshot?.signedIn == false || model.snapshot == nil && listed?.signed_in == false
    }
    var marker: String {
        if offline { return "Unreachable" }
        if error?.needsUpdate == true { return "Update needed" }
        if pending || model.snapshot?.active == true { return "Signing in" }
        if model.snapshot?.state == "not_installed" { return "Not installed" }
        if signedIn { return "Signed in" }
        if signedOut { return "Signed out" }
        return "Not verified"
    }
    var tone: Tone { offline ? .bad : signedIn ? .ok : signedOut ? .warn : .neutral }

    func take(_ result: Envelope, since: Date, cli: any CLIRunner) async {
        if result.succeeded, await model.receive(result, since: since, cli: cli) { missed = nil; return }
        missed = (since, result.succeeded ? .local("internal", "Could not read sign-in state", hint: "Check that this machine runs the current Airship.") : result)
    }
}

@MainActor @Observable final class AccountMachines {
    let runtime: String
    let name: String
    private(set) var rows: [AccountMachine]
    let cli: any CLIRunner
    private let mock: Bool
    private let machine: @MainActor (String) -> AccountMachine?
    private var presenting: String?
    private var reference: String?
    private var reading = 0
    private(set) var started = false
    private(set) var signingOut = false
    var hosts: [String] { rows.map(\.id) }
    var id: String { AccountID.make(runtime: runtime, name: name) }
    var status: [String] { ["runtimes", "sign-in-status", runtime, "--account", name] }
    var start: [String] { ["runtimes", "sign-in", runtime, "--account", name] }
    var add: [String] { AccountCommands.add(runtime: runtime, name: name) }
    var logout: [String] { ["accounts", "sign-out", id] }

    init(store: AirshipStore, runtime: String, name: String, hosts: [String]) {
        self.runtime = runtime
        self.name = name
        cli = store.cli
        mock = store.mock
        let machine: @MainActor (String) -> AccountMachine? = { [weak store] host in
            store.map { AccountMachine($0.runtimeSignIn(host: host, runtime: runtime, account: name), catalog: $0.launchCatalog) }
        }
        self.machine = machine
        rows = hosts.compactMap(machine)
    }

    func different(_ row: AccountMachine) -> Bool {
        guard let email = row.email, let expected = reference ?? rows.compactMap(\.email).first else { return false }
        return email.caseInsensitiveCompare(expected) != .orderedSame
    }

    var working: Bool { rows.contains { $0.pending || $0.model.busy } }

    var current: AccountMachine? {
        let ready = rows.filter { !$0.pending && $0.model.snapshot?.active == true && $0.error == nil }
        return ready.first { $0.id == presenting } ?? ready.first
    }

    func present() {
        presenting = current?.id
        current?.model.presentAttempt()
    }

    func command(_ row: AccountMachine) -> [String] {
        if row.addFailure != nil { return add }
        if row.error?.needsTerminal == true { return AccountCommands.signIn(id) }
        return row.error == row.model.failure ? row.model.failedCommand : status
    }

    var done: Bool {
        started && rows.contains(where: \.signedIn) && rows.allSatisfy {
            !$0.pending && ($0.error?.code == "unreachable" && $0.model.snapshot?.active != true || $0.signedIn && !different($0) && !$0.model.welcome)
        }
    }

    var canStart: Bool {
        rows.contains { !$0.offline && (!$0.signedIn || different($0)) }
    }

    private func check(_ host: String) async -> Envelope {
        let state = await AccountFanout.one(status, host: host, cli: cli)
        guard state.code == "bad_args", name == "default" else { return state }
        return await AccountFanout.one(Array(status.prefix(3)), host: host, cli: cli)
    }

    func refresh() async {
        guard !mock, !signingOut, !rows.contains(where: \.pending) else { return }
        reading += 1
        let turn = reading, since = Date()
        await withTaskGroup(of: Void.self) { group in
            await AccountFanout.run(status, hosts: hosts, cli: cli, single: { [self] in await check($0) }) { [self] host, result in
                guard turn == reading, let row = rows.first(where: { $0.id == host }) else { return }
                row.signOutResult = nil
                group.addTask { @MainActor in await row.take(result, since: since, cli: self.cli) }
            }
        }
    }

    func begin() async {
        guard !signingOut, !working else { return }
        if started && rows.contains(where: { $0.model.snapshot?.active == true }) { return }
        reading += 1
        started = true
        reference = rows.compactMap(\.email).first
        for row in rows {
            row.pending = true
            row.signOutResult = nil
            row.addFailure = nil
            row.missed = nil
        }
        if mock {
            for row in rows {
                if !row.signedIn, row.model.snapshot?.active != true { await row.model.start(cli, mock: true, grouped: true) }
                row.pending = false
            }
            return
        }
        var missing: [AccountMachine] = []
        await withTaskGroup(of: Void.self) { group in
            await AccountFanout.run(start, hosts: hosts, cli: cli, single: { [self] in await check($0) }) { [self] host, result in
                guard let row = rows.first(where: { $0.id == host }) else { return }
                if result.code == "unknown_account", name != "default" { missing.append(row) }
                else { group.addTask { @MainActor in await self.accept(result, row) } }
            }
            if !missing.isEmpty {
                await AccountFanout.run(add, hosts: missing.map(\.id), cli: cli) { [self] host, result in
                    guard let row = missing.first(where: { $0.id == host }) else { return }
                    if result.succeeded { group.addTask { @MainActor in await self.accept(nil, row) } }
                    else { row.addFailure = result; row.pending = false }
                }
            }
        }
    }

    private func accept(_ result: Envelope?, _ row: AccountMachine) async {
        defer { row.pending = false }
        let model = row.model
        if model.snapshot?.active == true, model.failure == nil {
            row.needsCompletion = true
            return
        }
        let state = result?.succeeded == true ? result?.data(as: RuntimeSignInState.self) : nil
        let active = state?.active == true, signedOut = !active && state?.signedIn == false && state?.installed != false
        if let result, !active, !signedOut {
            await row.take(result, since: Date(), cli: cli)
            return
        }
        await model.start(cli, mock: mock, grouped: true, supplied: active ? result : nil)
        if model.failure == nil, model.snapshot?.active == true || model.snapshot?.attempt != nil { row.needsCompletion = true }
    }

    func retry(_ row: AccountMachine) async {
        guard !row.pending, !row.model.busy else { return }
        row.pending = true
        row.addFailure = nil
        row.signOutResult = nil
        row.missed = nil
        if row.model.snapshot?.active == true {
            await row.model.read(cli)
            row.pending = false
            return
        }
        if !mock, !different(row) {
            let state = await check(row.id)
            if state.code == "unknown_account", name != "default" {
                let added = await cli.run(add, host: row.id)
                if !added.succeeded { row.addFailure = added; row.pending = false; return }
            } else if !state.succeeded || state.data?["state"]?.string == "signed_in" && !row.needsCompletion {
                await accept(state, row)
                return
            }
        }
        await accept(nil, row)
    }

    func signOut(force row: AccountMachine? = nil) async {
        guard !signingOut, !working, row == nil || row?.signOutResult?.code == "busy" else { return }
        signingOut = true
        defer { signingOut = false }
        reading += 1
        started = false
        reference = nil
        if let row {
            record(await AccountFanout.one(logout + ["--force"], host: row.id, cli: cli), row)
        } else {
            for machine in rows { machine.signOutResult = nil }
            await AccountFanout.run(logout, hosts: hosts, cli: cli, once: true) { [self] host, result in
                if !hosts.contains(host), let added = machine(host) { rows.append(added) }
                if let machine = rows.first(where: { $0.id == host }) { record(result, machine) }
            }
        }
    }

    func record(_ result: Envelope, _ row: AccountMachine) {
        row.addFailure = nil
        row.signOutResult = result
        guard !result.notSent else { return }
        row.needsCompletion = false
        row.missed = nil
        let verified = result.succeeded && result.data?["state"]?.string == "signed_out"
        row.model.settleSignOut(verified ? false : result.code == "sign_out_failed" ? true : nil)
    }
}

@MainActor extension AirshipStore {
    var accountHosts: [String] { hosts.filter { host in inventory.contains { $0.id == host } } }

    func confirmSignOut(_ group: AccountMachines) async -> Envelope? {
        guard !mock else { return nil }
        let read = await reloadInventory(report: false)
        guard read.succeeded else { return read }
        return group.hosts == accountHosts ? nil : .local("hosts_changed", "The machine list changed", hint: "Close this sheet and check the new list before signing out.")
    }

    func machines(_ model: RuntimeSignInModel) -> AccountMachines {
        if let group = accountMachines[model.id], group.hosts == accountHosts, group.cli === cli { return group }
        let group = AccountMachines(store: self, runtime: model.runtime, name: model.account, hosts: accountHosts)
        accountMachines[model.id] = group
        return group
    }
}
