import Foundation

@main struct AccountMachinesHarness {
    @MainActor static func main() async throws {
        let runner = SignInRunner(), host = runner.host
        let store = AirshipStore(env: [:], runner: runner)
        defer { store.shutdown() }
        store.inventory = ["studio", "box-a", "box-b", "box-c"].map { InventoryHost(id: $0) }
        store.cli = HostCommands(runner, store: store)
        let url = URL(fileURLWithPath: "Fixtures/account-machines.json")
        let text = try String(contentsOf: url, encoding: .utf8)
        let fixtures = try JSONDecoder().decode([String: Envelope].self, from: Data(text.utf8))
        let defaults = try JSONDecoder().decode([String: Envelope].self, from: Data(text.replacingOccurrences(of: "codex:work", with: "codex:default").utf8))
        func fixture(_ key: String) -> Envelope {
            guard let answer = fixtures[key] else { preconditionFailure("Missing fixture") }
            return answer
        }

        let local = store.runtimeSignIn(host: "studio", runtime: "codex", account: "work")
        let group = store.machines(local)
        let a = group.rows[1], b = group.rows[2], c = group.rows[3]
        var browsers: [String] = [], copies: [String] = []
        for row in group.rows {
            row.model.pause = .seconds(3600)
            row.model.effects = SignInEffects(open: { [id = row.id] _ in browsers.append(id) }, copy: { copies.append($0) })
        }
        let status = "runtimes sign-in-status codex --account work --host "
        let start = "runtimes sign-in codex --account work"
        await host.answer(status + "all", fixture("markers"))
        await group.refresh()
        precondition(group.canStart && group.rows[0].signedIn && !a.signedIn && !b.signedIn && c.offline)
        await host.answer(start + " --host all", fixture("missing"))
        await host.answer("accounts add codex work --host all", .success(.object(["hosts": .array([.object(["host": .string(b.id), "account": .string("codex:work")])])])))
        await host.answer(start + " --host box-b", AccountFanout.response(fixture("device"), host: b.id))
        await group.begin()
        precondition(a.model.phase == .waiting && b.model.phase == .waiting && group.current === a && browsers.isEmpty)
        group.present()
        let reopened = store.machines(local)
        await reopened.begin()
        reopened.present()
        let starts = await host.count(start + " --host all"), adds = await host.count("accounts add codex work --host all")
        precondition(starts == 1 && adds == 1 && browsers == ["box-a"] && copies == ["ABCD-EFGH"])
        precondition(local.snapshot?.email == "person@example.com" && c.offline && !group.done)

        func finish(_ id: String, email: String, outcome: String = "signed_in") -> Envelope {
            RuntimeSignInHarness.state("signed_in", ["attempt": .string(id), "email": .string(email), "attempt_state": .string(outcome)])
        }
        await host.answer(status + a.id, finish("first", email: "PERSON@example.com"))
        a.model.stop()
        a.model.pause = .zero
        await a.model.read(runner)
        precondition(group.current === b && !group.different(a))
        group.present()
        precondition(browsers == ["box-a", "box-b"] && copies == ["ABCD-EFGH", "JKLM-NPQR"])
        await host.answer(status + b.id, finish("second", email: "other@example.com"))
        await b.model.read(runner)
        precondition(group.different(b) && !group.done)
        await host.answer(start + " --host box-b", RuntimeSignInHarness.state("waiting", ["attempt": .string("third"), "manual_code": .bool(true)]))
        await group.retry(b)
        let submit = start + " --attempt third --code synthetic-input --host box-b"
        await host.answer(submit, finish("third", email: "person@example.com", outcome: "expired"))
        await b.model.update(runner, mock: false, code: "synthetic-input")
        precondition(!b.signedIn && !group.done && !b.model.copyableCommand.contains("synthetic-input"))
        await host.answer(status + b.id, finish("third", email: "person@example.com", outcome: "expired"))
        await group.retry(b)
        b.model.stop()
        b.model.pause = .zero
        await host.answer(status + b.id, finish("third", email: "person@example.com"))
        await b.model.read(runner)
        for _ in 0..<100 where !group.done { await Task.yield() }
        precondition(group.done && c.offline && !group.different(b))

        let logout = "accounts sign-out codex:work"
        await host.answer(logout + " --host all", fixture("results"))
        await group.signOut()
        precondition(!group.rows[0].signedIn && a.signOutResult?.code == "busy" && a.signedIn && c.offline)
        precondition(b.signOutResult?.code == "sign_out_unconfirmed" && !b.signedIn && b.model.snapshot?.signedIn == nil)
        let listed = RuntimeAccount(id: "codex:work", signed_in: true)
        precondition(listed.standing(b.model, listedAt: .distantPast) == .unknown)
        let signedOut = ["host": "box-a", "runtime": "codex", "account": "codex:work", "state": "signed_out", "native_exit": "success"].mapValues(JSONValue.string)
        await host.answer(logout + " --force --host box-a", .success(.object(["hosts": .array([.object(signedOut)])])))
        await group.signOut(force: a)
        precondition(a.signOutResult?.succeeded == true && a.model.snapshot?.signedIn == false)
        let signs = await host.calls.filter { $0.starts(with: ["accounts", "sign-out"]) }
        precondition(!a.signedIn && signs.count == 2 && signs.last?.suffix(3) == ["--force", "--host", "box-a"])
        await host.answer(logout + " --host all", fixture("uncertain"))
        await group.signOut()
        precondition(b.signOutResult?.succeeded == false && b.signedIn && !a.offline && a.model.snapshot?.signedIn == nil)
        precondition(group.hosts.last == "box-d" && group.rows.last?.signOutResult?.succeeded == true)
        let limits = await host.limits
        for (args, deadline) in [(logout, 120.0), (status.replacingOccurrences(of: " --host ", with: ""), 8), (start, 30)] {
            precondition(limits[args + " --host all", default: 0] > deadline, "The service answers before the app gives up")
        }
        await legacy(store, host)
        await olderMachine(store, host, defaults["inconclusive"] ?? .success())
        await ordering(store, host)
        await inventory(store, host)
        print("Account sign-in resumes across machines, verifies each attempt and identity, and limits forced sign-out to the busy host.")
    }

    @MainActor static func legacy(_ store: AirshipStore, _ host: SignInHost) async {
        let refused = Envelope.local("bad_args", "Pass one host")
        let group = store.machines(store.runtimeSignIn(host: "studio", runtime: "claude", account: "team"))
        let status = "runtimes sign-in-status claude --account team --host ", start = "runtimes sign-in claude --account team --host "
        for args in [status, start, "accounts ls --host ", "accounts sign-out claude:team --host "] { await host.answer(args + "all", refused) }
        await host.answer(status + "studio", RuntimeSignInHarness.state("signed_in"))
        await host.answer(status + "box-a", RuntimeSignInHarness.state("signed_out"))
        await host.answer(status + "box-b", .local("unknown_command", "Not available"))
        await host.answer(status + "box-c", .local("unreachable", "No reply"))
        await host.answer(start + "box-a", RuntimeSignInHarness.state("waiting", ["attempt": .string("one")]))
        await host.answer("accounts ls --host studio", .success(.object(["accounts": .array([.object(["id": .string("claude:team")])])])))
        _ = await store.launchCatalog.listAccounts(runner: store.cli, hosts: group.hosts)
        precondition(store.launchCatalog.snapshot.account(host: "studio", id: "claude:team") != nil)
        await host.hold(status + "box-c")
        let reading = Task { await group.refresh() }
        await RuntimeSignInHarness.wait("Healthy machines publish before the last host answers") { group.rows[0].signedIn && group.rows[1].model.snapshot?.signedIn == false }
        await RuntimeSignInHarness.wait("The unreachable machine is outstanding") { await host.isHeld(status + "box-c") }
        await host.release(status + "box-c")
        await reading.value
        await group.begin()
        let calls = await host.calls.filter { $0.starts(with: ["runtimes", "sign-in", "claude"]) }
        precondition(calls.count == 2 && group.current?.id == "box-a" && group.rows[3].offline)
        let old = group.rows[2]
        precondition(old.error?.needsUpdate == true && old.model.failure == nil)
        await host.answer("accounts sign-out claude:team --host box-c", .local("unreachable", "No reply"))
        await group.signOut()
        let count = await host.count("accounts sign-out claude:team --host box-c")
        precondition(count == 1 && group.rows[3].offline)
    }

    @MainActor static func olderMachine(_ store: AirshipStore, _ host: SignInHost, _ reply: Envelope) async {
        let group = store.machines(store.runtimeSignIn(host: "studio", runtime: "codex", account: "default"))
        let older = group.rows[1], unsure = group.rows[2], slow = group.rows[3]
        let status = "runtimes sign-in-status codex --account default --host ", start = "runtimes sign-in codex --account default --host "
        await host.answer(status + "all", reply)
        await host.answer(status + "box-a", RuntimeSignInHarness.state("signed_in", ["email": .string("person@example.com")]))
        await group.refresh()
        precondition(older.signedIn && !slow.offline && slow.error != nil)
        precondition(group.rows.allSatisfy { $0.model.failure == nil && $0.model.phase == .idle }, "A failed check is not a failed sign-in")
        await host.answer(start + "all", reply)
        await group.begin()
        let fresh = await host.count(start + "box-a")
        precondition(fresh == 0 && older.signedIn && !group.done, "A signed-in older machine keeps its login")
        precondition(unsure.model.phase == .idle && !unsure.signedIn && unsure.model.snapshot?.signedIn == nil)

        await host.answer(status + "box-a", RuntimeSignInHarness.state("signed_out"))
        await host.answer(start + "box-a", .local("sign_in_unsupported", "No structured sign-in"))
        await group.retry(older)
        precondition(older.error?.needsUpdate == false && !older.signedIn && group.command(older) == ["accounts", "sign-in", "codex:default"])

        let accounts = ["default", "work"].map { JSONValue.object(["id": .string("codex:" + $0), "name": .string($0), "home": .null]) }
        await host.answer("accounts ls --host all", .success(.object(["hosts": .array([.object(["host": .string("studio"), "accounts": .array(accounts)])])])))
        _ = await store.launchCatalog.listAccounts(runner: store.cli, hosts: ["studio"])
        precondition(store.launchCatalog.snapshot.accounts["studio"]?.map(\.removable) == [false, true])
    }

    @MainActor static func ordering(_ store: AirshipStore, _ host: SignInHost) async {
        let group = store.machines(store.runtimeSignIn(host: "studio", runtime: "claude", account: "late"))
        let status = "runtimes sign-in-status claude --account late --host ", start = "runtimes sign-in claude --account late --host "
        await host.answer(start + "all", .local("bad_args", "Pass one host"))
        for row in group.rows {
            row.model.pause = .seconds(3600)
            await host.answer(status + row.id, RuntimeSignInHarness.state(row.id == "studio" ? "signed_in" : "signed_out"))
            await host.answer(start + row.id, RuntimeSignInHarness.state("waiting", ["attempt": .string(row.id), "url": .string("https://example.invalid/sign-in")]))
        }
        await host.hold(status + "box-a")
        let starting = Task { await group.begin() }
        await RuntimeSignInHarness.wait("A ready machine does not wait for a slow one") { group.current != nil && group.rows[2].model.phase == .waiting && !group.rows[2].pending }
        group.present()
        let first = group.current?.id
        precondition(group.rows[1].pending && first != "box-a")
        await RuntimeSignInHarness.wait("The slow machine is outstanding") { await host.isHeld(status + "box-a") }
        await host.release(status + "box-a")
        await starting.value
        precondition(group.rows[1].model.phase == .waiting && group.current?.id == first, "A late machine does not interrupt the current one")
    }

    @MainActor static func inventory(_ store: AirshipStore, _ host: SignInHost) async {
        let group = store.machines(store.runtimeSignIn(host: "studio", runtime: "claude", account: "late"))
        let hosts = (group.hosts + ["box-e"]).map { JSONValue.object(["id": .string($0)]) }
        await host.answer("host ls", .success(.object(["hosts": .array(hosts)])))
        let changed = await store.confirmSignOut(group)
        precondition(changed != nil && group.hosts != store.accountHosts)
        let current = await store.confirmSignOut(store.machines(group.rows[0].model))
        precondition(current == nil)
    }
}
