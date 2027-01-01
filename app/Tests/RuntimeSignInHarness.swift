import Foundation

actor SignInHost {
    private(set) var calls: [[String]] = []
    private(set) var limits: [String: TimeInterval] = [:]
    private var answers: [String: [Envelope]] = [:]
    private var held: [String: CheckedContinuation<Void, Never>] = [:]
    private var holding: Set<String> = []

    func answer(_ key: String, _ envelopes: Envelope...) { answers[key] = envelopes }
    func hold(_ key: String) { holding.insert(key) }
    func isHeld(_ key: String) -> Bool { held[key] != nil }
    func release(_ key: String) { holding.remove(key); held.removeValue(forKey: key)?.resume() }
    func count(_ key: String) -> Int { calls.filter { $0.joined(separator: " ") == key }.count }

    func run(_ args: [String], host: String?, timeout: TimeInterval? = nil) async -> Envelope {
        let call = CLIArgs.full(args, host: host).filter { $0 != "--json" }, key = call.joined(separator: " ")
        calls.append(call)
        limits[key] = timeout ?? CLIArgs.timeout(for: args)
        precondition(answers[key] != nil || !call.contains("--attempt"), "Unexpected sign-in input: " + key)
        let result = answers[key]?.first ?? .success()
        if let left = answers[key], left.count > 1 { answers[key] = Array(left.dropFirst()) }
        if holding.contains(key) { await withCheckedContinuation { held[key] = $0 } }
        return result
    }
}

final class SignInRunner: CLIRunner {
    let path: String? = "/fixture/airship"
    let host = SignInHost()
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope { await self.host.run(args, host: host, timeout: timeout) }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { .local("unexpected_call", "Sign-in must use the CLI runner") }
}

@MainActor private final class Seen { var opened: [URL] = []; var copied: [String] = [] }

@main struct RuntimeSignInHarness {
    static let google = "https://accounts.google.com/o/oauth2/auth?client_id=synthetic&redirect_uri=https://antigravity.google/oauth-callback&response_type=code"

    static func state(_ state: String, _ fields: [String: JSONValue] = [:]) -> Envelope {
        .success(.object(fields.merging(["state": .string(state), "future": .bool(true)]) { _, new in new }))
    }
    static func check(_ value: Bool, _ message: String) { precondition(value, message) }
    @MainActor static func wait(_ message: String, _ ready: () async -> Bool) async {
        let deadline = ContinuousClock.now + .seconds(15)
        while !(await ready()) {
            guard ContinuousClock.now < deadline else { preconditionFailure(message) }
            try? await Task.sleep(for: .milliseconds(10))
        }
    }

    @MainActor private static func model(_ store: AirshipStore, _ seen: Seen, host: String = "box-a", runtime: String, account: String) -> RuntimeSignInModel {
        let model = store.runtimeSignIn(host: host, runtime: runtime, account: account)
        model.pause = .milliseconds(20)
        model.effects.open = { seen.opened.append($0) }
        model.effects.copy = { seen.copied.append($0) }
        return model
    }

    @MainActor static func main() async throws {
        let runner = SignInRunner(), host = runner.host, seen = Seen()
        let store = AirshipStore(env: [:], runner: runner)
        defer { store.shutdown() }
        try await completion(store, runner, host, seen)
        await endings(store, runner, host, seen)
        await olderHosts(store, runner, host, seen)
        await panes(store, host, seen)
        urls()
        print("Sign-in follows one attempt per machine and account, reloads accounts on success and falls back to the managed pane on older hosts.")
    }

    @MainActor private static func completion(_ store: AirshipStore, _ runner: SignInRunner, _ host: SignInHost, _ seen: Seen) async throws {
        let start = "runtimes sign-in codex --account work --host box-a", status = "runtimes sign-in-status codex --account work --host box-a"
        let waiting = state("waiting", ["attempt": .string("one"), "account": .string("codex:work"), "url": .string("https://auth.openai.com/codex/device"), "device_code": .string("ABCD-EFGH")])
        await host.answer(start, state("starting", ["attempt": .string("one")]))
        await host.answer(status, waiting, waiting, state("signed_in", ["attempt": .string("one")]))
        let row = JSONValue.object(["id": .string("codex:work"), "runtime": .string("codex"), "name": .string("work"), "signed_in": .bool(true), "email": .string("work@example.com")])
        let refresh = "accounts ls --refresh --host box-a"
        await host.answer(refresh, .success(.object(["accounts": .array([row])])))
        let work = model(store, seen, runtime: "codex", account: "codex:work"), other = model(store, seen, host: "box-b", runtime: "codex", account: "codex:work")
        let account = RuntimeAccount(id: "codex:work", runtime: "codex", name: "work", signed_in: false)
        check(account.standing(work) == .signedOut && account.standing(work).needsSignIn, "A signed-out account offers sign-in")
        check(RuntimeAccount(id: "codex:work").standing(work) == .unknown && RuntimeAccount(id: "codex:work", signed_in: true).standing(work) == .signedIn, "Unknown is never shown as signed out")
        check(account.standing(RuntimeSignInModel(host: "box-a", runtime: "codex")) == .signedOut, "An unread model defers to the account list")
        work.snapshot = RuntimeSignInState(installed: false, state: "not_installed")
        check(account.standing(work) == .notInstalled && !account.standing(work).needsSignIn, "A missing runtime offers no sign-in")
        work.pause = .seconds(1)
        await host.hold(refresh)
        store.startSignIn(work)
        await wait("Sign-in reaches the browser step") { work.phase == .waiting }
        check(account.standing(work) == .signingIn && work === store.runtimeSignIn(host: "box-a", runtime: "codex", account: "work"), "Reopening Settings finds the live attempt")
        await wait("Success starts an account refresh") { await host.isHeld(refresh) }
        check(work.phase == .done, "Success stays visible while refreshing the account")
        await host.release(refresh)
        await wait("Success reports the refreshed identity") { work.phase == .done && work.snapshot?.email == "work@example.com" }
        check(store.launchCatalog.snapshot.account(host: "box-a", id: "codex:work")?.signed_in == true, "Success reloads the machine's accounts")
        check(seen.opened.count == 1 && seen.copied == ["ABCD-EFGH"], "The browser opens once and the device code is copied once")
        check(work.recoveredLogin(since: 1) && other.snapshot == nil, "Completion belongs to its own machine")
        await wait("Success collapses") { work.phase == .idle }
        check(account.standing(work, listedAt: .distantPast) == .signedIn && account.standing(work, listedAt: .distantFuture) == .signedOut, "The newer of the account list and the sign-in state wins")
        let polls = await host.count(status)
        try await Task.sleep(for: .milliseconds(100))
        let later = await host.count(status)
        check(polls == 3 && later == polls, "Polling stops with the attempt")
    }

    @MainActor private static func endings(_ store: AirshipStore, _ runner: SignInRunner, _ host: SignInHost, _ seen: Seen) async {
        let start = "runtimes sign-in claude --account team --host box-a", status = "runtimes sign-in-status claude --account team --host box-a"
        let waiting = state("waiting", ["attempt": .string("two"), "url": .string("https://example.invalid/sign-in"), "manual_code": .bool(true), "input_required": .bool(true)])
        let team = model(store, seen, runtime: "claude", account: "claude:team"), opened = seen.opened.count
        await host.answer(start, waiting)
        await host.answer(status, waiting)
        await host.answer("runtimes sign-in claude --account team --attempt two --cancel --host box-a", state("signed_in", ["attempt": .string("two")]))
        await host.hold(status)
        await team.start(runner, mock: false)
        await wait("A poll is in flight") { await host.isHeld(status) }
        check(team.phase == .waiting && seen.opened.count == opened, "An unlisted address is never opened")
        await team.update(runner, mock: false)
        check(team.phase == .idle && team.snapshot?.state == "cancelled" && !team.recoveredLogin(since: nil), "Cancelling a signed-in account is not a new sign-in")
        await host.release(status)
        try? await Task.sleep(for: .milliseconds(60))
        check(team.snapshot?.state == "cancelled", "A late answer cannot revive a cancelled attempt")

        await host.answer(status, state("expired", ["attempt": .string("two")]))
        await team.start(runner, mock: false)
        await wait("Expiry ends the attempt") { team.phase == .ended("Sign-in expired before it finished") }
        check(team.copyableCommand == "airship " + start, "An ended attempt keeps a copyable command")

        let past = JSONValue.number(1), signed: [String: JSONValue] = ["attempt": .string("two"), "logged_in": .bool(true), "expires_at": past]
        for (own, phase) in [(nil, SignInPhase.ended("Sign-in expired before it finished")), ("expired", .ended("Sign-in expired before it finished")), ("failed", .ended("Sign-in did not finish")), ("cancelled", .idle), ("signed_in", .done)] as [(String?, SignInPhase)] {
            await host.answer(status, state("signed_in", signed.merging(own.map { ["attempt_state": .string($0)] } ?? [:]) { _, new in new }))
            let refresh = "accounts ls --refresh --host box-a"
            if phase == .done { await host.hold(refresh) }
            await team.start(runner, mock: false)
            await wait("The attempt ends by its own outcome: " + (own ?? "absent")) { team.snapshot?.active == false }
            if phase == .done { await wait("Successful attempt refreshes accounts") { await host.isHeld(refresh) } }
            check(team.phase == phase && team.recoveredLogin(since: nil) == (own == "signed_in"), "A healthy account does not make an ended attempt a success: " + (own ?? "absent"))
            if phase == .done { await host.release(refresh) }
        }
        await wait("Success collapses") { team.phase == .idle }

        let submit = "runtimes sign-in claude --account team --attempt two --code synthetic#code --host box-a"
        let lost = CLIArgs.missingResult(ShellResult(status: -2, out: Data(), err: "", timedOut: true), args: submit.components(separatedBy: " "))
        let echoed = CLIArgs.missingResult(ShellResult(status: 2, out: Data(), err: "unexpected synthetic#code"), args: ["runtimes", "sign-in", "claude", "--code=synthetic#code"])
        check(lost.code == "timeout" && !"\(lost) \(echoed)".contains("synthetic#code"), "A lost reply never repeats the code")
        for answer in [lost, echoed, .local("bad_args", "Refused synthetic#code", hint: submit)] {
            await host.answer(status, waiting)
            await host.answer(submit, answer)
            await team.start(runner, mock: false)
            await team.update(runner, mock: false, code: "synthetic#code")
            let kept = "\(String(describing: team.failure)) \(team.phase) \(team.copyableCommand)"
            check(team.failure?.code == answer.code && !kept.contains("synthetic#code") && !kept.contains("--code"), "A failed submission keeps no code")
        }

        await host.answer(status, waiting)
        await host.answer(submit, .local("sign_in_changed", "This attempt ended"))
        await team.start(runner, mock: false)
        await team.update(runner, mock: false, code: "synthetic#code")
        try? await Task.sleep(for: .milliseconds(60))
        check(team.phase == .ended("This attempt ended") && team.copyableCommand == "airship " + status, "A refused code is reported without repeating it")
        await host.answer(status, state("waiting", ["attempt": .string("else"), "account": .string("claude:default")]))
        await team.read(runner)
        check(team.snapshot?.attempt == "two" && team.failure != nil, "Another account's attempt is never adopted")
        team.stop()
    }

    @MainActor private static func olderHosts(_ store: AirshipStore, _ runner: SignInRunner, _ host: SignInHost, _ seen: Seen) async {
        let refused = Envelope.local("bad_args", "unknown command argument"), plain = "runtimes sign-in codex --host box-c"
        let standard = model(store, seen, host: "box-c", runtime: "codex", account: "codex:default")
        let named = "runtimes sign-in codex --account default --host box-c"
        await host.answer(named, state("waiting", ["attempt": .string("three")]))
        await standard.start(runner, mock: false)
        standard.stop()
        var retries = await host.count(plain)
        check(standard.snapshot?.attempt == "three" && retries == 0, "The default account is always named")
        await host.answer(named, refused)
        await host.answer(plain, state("waiting", ["attempt": .string("four")]))
        await standard.start(runner, mock: false)
        standard.stop()
        retries = await host.count(plain)
        check(standard.snapshot?.attempt == "four" && retries == 1, "An older host is asked once more without the option")

        for (runtime, account, answer) in [("codex", "work", refused), ("antigravity", "default", Envelope.local("sign_in_unsupported", "No structured sign-in"))] {
            let id = runtime + ":" + account, unit = "signin-" + runtime + "-" + account
            let model = model(store, seen, host: "box-c", runtime: runtime, account: id)
            await host.answer("runtimes sign-in " + runtime + " --account " + account + " --host box-c", answer)
            await host.answer("accounts sign-in " + id + " --host box-c", .success(.object(["unit": .string(unit)])))
            await model.start(runner, mock: false)
            check(model.terminalUnit == unit && model.terminalHost == "box-c" && model.phase == .idle, "Unsupported sign-in falls back to the managed pane")
        }
        let mocked = RuntimeSignInModel(host: "box-c", runtime: "claude"), before = await host.calls.count
        await mocked.start(runner, mock: true)
        await mocked.update(runner, mock: true, code: "synthetic")
        let calls = await host.calls
        check(mocked.phase == .done && calls.count == before, "Mock sign-in never runs a command")
    }

    @MainActor private static func panes(_ store: AirshipStore, _ host: SignInHost, _ seen: Seen) async {
        let name = "signin-codex-work", key = "box-d|" + name
        func frame(_ id: String, _ activity: String) { store.applyFeedLine(.host(id: "box-d", status: HostStatus(id: "box-d", reachable: true, units: [Unit(name: name, activity: activity, unit_id: id)]), ts: nil)) }
        await host.answer("accounts sign-in codex:work --host box-d", .success(.object(["unit": .string(name)])))
        await host.answer("runtimes sign-in-status codex --account work --host box-d", .local("bad_args", "unknown command argument"))
        let row = JSONValue.object(["id": .string("codex:work"), "runtime": .string("codex"), "name": .string("work"), "signed_in": .bool(true)])
        await host.answer("accounts ls --refresh --host box-d", .success(.object(["accounts": .array([row])])))
        let work = model(store, seen, host: "box-d", runtime: "codex", account: "codex:work")
        frame("old", "done")
        store.startSignIn(work, terminal: true)
        await wait("The managed pane opens") { store.terminal?.id == key }
        frame("old", "done")
        check(store.terminal?.id == key && !store.settingsOpen, "An earlier finished pane does not end this one")
        frame("new", "working")
        frame("new", "done")
        check(store.terminal == nil && store.settingsOpen && store.settingsTab == "Accounts" && store.accountsHost == "box-d", "A finished pane returns to the machine's accounts")
        await wait("A finished pane reloads accounts") { await host.count("accounts ls --refresh --host box-d") == 1 }
        await wait("A finished pane on an older host recovers the login") { work.recoveredLogin(since: 1) }
    }

    static func urls() {
        check(RuntimeSignInState(state: "waiting", url: google).browserURL != nil, "The reviewed Google address opens")
        for bad in [google.replacingOccurrences(of: "antigravity.google", with: "antigravity.invalid"), google.replacingOccurrences(of: "=code", with: "=token"),
                    google + "&redirect_uri=https://example.invalid", google + "#fragment", "https://claude.ai/oauth%2Fauthorize", "https://claude%2Eai/oauth/authorize", google.replacingOccurrences(of: "/auth?", with: "/v2/auth?"),
                    google.replacingOccurrences(of: "google.com/", with: "google.com:444/"), google.replacingOccurrences(of: "https://accounts", with: "https://user@accounts"),
                    google.replacingOccurrences(of: "https://accounts", with: "http://accounts"), "https://accounts.google.com/o/oauth2/auth"] {
            check(RuntimeSignInState(state: "waiting", url: bad).browserURL == nil, "Unreviewed address allowed: " + bad)
        }
    }
}
