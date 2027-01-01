import Foundation

@main struct AccountMachinesHarness {
    @MainActor static func main() async throws {
        let runner = SignInRunner(), host = runner.host
        let store = AirshipStore(env: [:], runner: runner)
        defer { store.shutdown() }
        store.inventory = ["studio", "box-a", "box-b", "box-c"].map { InventoryHost(id: $0) }
        store.cli = HostCommands(runner, store: store)
        let url = URL(fileURLWithPath: "Fixtures/account-machines.json")
        let fixtures = try JSONDecoder().decode([String: Envelope].self, from: Data(contentsOf: url))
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
        await host.answer("accounts add codex work --host all", .success(.object(["hosts": .array([.object(["host": .string(b.id)])])])))
        await host.answer(start + " --host box-b", AccountFanout.response(fixture("device"), host: b.id))
        await group.begin()
        precondition(a.model.phase == .waiting && b.model.phase == .waiting && group.current === a && browsers.isEmpty)
        group.current?.model.presentAttempt()
        let reopened = store.machines(local)
        await reopened.begin()
        reopened.current?.model.presentAttempt()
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
        group.current?.model.presentAttempt()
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
        precondition(!group.rows[0].signedIn && a.signOutResult?.code == "busy" && c.offline)
        await host.answer(logout + " --force --host box-a", RuntimeSignInHarness.state("signed_out"))
        await group.signOut(force: a)
        let signs = await host.calls.filter { $0.starts(with: ["accounts", "sign-out"]) }
        precondition(!a.signedIn && signs.count == 2 && signs.last?.suffix(3) == ["--force", "--host", "box-a"])
        await legacy(store, host)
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
        precondition(old.error?.needsUpdate == true && old.model.copyableCommand.contains("box-b"))
        await host.answer("accounts sign-out claude:team --host box-c", .local("unreachable", "No reply"))
        await group.signOut()
        let count = await host.count("accounts sign-out claude:team --host box-c")
        precondition(count == 1 && group.rows[3].offline)
    }
}
