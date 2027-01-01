import Foundation
import Observation

enum AccountFanout {
    @MainActor static func run(_ args: [String], hosts: [String], cli: any CLIRunner,
                               single: (@MainActor (String) async -> Envelope)? = nil,
                               publish: @MainActor (String, Envelope) -> Void) async {
        guard !hosts.isEmpty else { return }
        let all = await cli.run(args, host: "all")
        guard !Task.isCancelled else { return }
        if ["bad_args", "invalid_value", "single_host", "unknown_command", "host_not_ready"].contains(all.code ?? "") {
            await withTaskGroup(of: (String, Envelope).self) { group in
                for host in hosts {
                    group.addTask { @MainActor in
                        let result: Envelope
                        if let single { result = await single(host) }
                        else { result = await cli.run(args, host: host) }
                        return (host, result)
                    }
                }
                for await (host, result) in group where !Task.isCancelled { publish(host, result) }
            }
            return
        }
        for host in hosts { publish(host, response(all, host: host)) }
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
    var needsUpdate: Bool { ["bad_args", "unknown_command", "not_implemented", "sign_in_unsupported", "version_skew"].contains(code ?? "") }
    var offline: Bool { error?.kind == "unreachable" || ["unreachable", "timeout", "service_unavailable", "host_not_ready"].contains(code ?? "") }
}

@MainActor @Observable final class AccountMachine: Identifiable {
    let model: RuntimeSignInModel
    let catalog: LaunchCatalog
    nonisolated let id: String
    var pending = false
    var needsCompletion = false
    var addFailure: Envelope?
    var signOutResult: Envelope?

    init(_ model: RuntimeSignInModel, catalog: LaunchCatalog) {
        id = model.host
        self.model = model
        self.catalog = catalog
    }

    private var listed: RuntimeAccount? { catalog.snapshot.account(host: id, id: model.id) }
    var error: Envelope? { addFailure ?? model.failure }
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
        error?.code == "unknown_account" || model.snapshot?.signedIn == false || model.snapshot == nil && listed?.signed_in == false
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
}

@MainActor @Observable final class AccountMachines {
    let runtime: String
    let name: String
    let rows: [AccountMachine]
    let cli: any CLIRunner
    private let mock: Bool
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
        rows = hosts.map { AccountMachine(store.runtimeSignIn(host: $0, runtime: runtime, account: name), catalog: store.launchCatalog) }
    }

    func different(_ row: AccountMachine) -> Bool {
        guard let email = row.email, let expected = reference ?? rows.compactMap(\.email).first else { return false }
        return email.caseInsensitiveCompare(expected) != .orderedSame
    }

    var working: Bool { rows.contains { $0.pending || $0.model.busy } }

    var current: AccountMachine? {
        for row in rows {
            if row.pending { return nil }
            if row.model.snapshot?.active == true && row.error == nil { return row }
        }
        return nil
    }

    var done: Bool {
        started && rows.contains(where: \.signedIn) && rows.allSatisfy {
            !$0.pending && ($0.offline || $0.signedIn && !different($0) && !$0.model.welcome)
        }
    }

    var canStart: Bool {
        rows.contains { !$0.offline && (!$0.signedIn || different($0)) }
    }

    func refresh() async {
        guard !mock, !signingOut, !rows.contains(where: \.pending) else { return }
        reading += 1
        let turn = reading, since = Date()
        await withTaskGroup(of: Void.self) { group in
            await AccountFanout.run(status, hosts: hosts, cli: cli) { [self] host, result in
                guard turn == reading, let row = rows.first(where: { $0.id == host }) else { return }
                row.signOutResult = nil
                group.addTask { @MainActor in await row.model.receive(result, since: since, cli: self.cli) }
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
            await AccountFanout.run(start, hosts: hosts, cli: cli, single: { [self] host in
                var state = await cli.run(status, host: host)
                if state.code == "bad_args", name == "default" { state = await cli.run(Array(status.prefix(3)), host: host) }
                guard state.succeeded, let checked = state.data(as: RuntimeSignInState.self),
                      checked.signedIn != true, !checked.active, checked.installed != false else { return state }
                return await cli.run(start, host: host)
            }) { [self] host, result in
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
        if let result, result.succeeded, result.data?["state"]?.string == "signed_in" {
            await model.receive(result, since: Date(), cli: cli)
        } else {
            await model.start(cli, mock: mock, grouped: true, supplied: result)
            if model.failure == nil, model.snapshot?.active == true || model.snapshot?.attempt != nil { row.needsCompletion = true }
        }
    }

    func retry(_ row: AccountMachine) async {
        guard !row.pending, !row.model.busy else { return }
        row.pending = true
        row.addFailure = nil
        row.signOutResult = nil
        if row.model.snapshot?.active == true {
            await row.model.read(cli)
            row.pending = false
            return
        }
        if !mock, !different(row) {
            let state = await cli.run(status, host: row.id)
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
            let result = await cli.run(logout + ["--force"], host: row.id)
            record(result, row)
        } else {
            for machine in rows { machine.signOutResult = nil }
            await AccountFanout.run(logout, hosts: hosts, cli: cli) { [self] host, result in
                if let machine = rows.first(where: { $0.id == host }) { record(result, machine) }
            }
        }
    }

    func record(_ result: Envelope, _ row: AccountMachine) {
        if result.succeeded { row.needsCompletion = false }
        row.addFailure = nil
        row.signOutResult = result
        if result.succeeded { row.model.signedOut(verified: result.data?["state"]?.string == "signed_out") }
    }
}

@MainActor extension AirshipStore {
    var accountHosts: [String] { hosts.filter { host in inventory.contains { $0.id == host } } }

    func machines(_ model: RuntimeSignInModel) -> AccountMachines {
        if let group = accountMachines[model.id], group.hosts == accountHosts, group.cli === cli { return group }
        let group = AccountMachines(store: self, runtime: model.runtime, name: model.account, hosts: accountHosts)
        accountMachines[model.id] = group
        return group
    }
}
