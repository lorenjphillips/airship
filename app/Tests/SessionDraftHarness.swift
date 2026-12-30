import Foundation

private final class DraftPreferences: UserDefaults {
    private let lock = NSLock()
    private var writes = 0
    private var mainWrites = 0
    var draftWrites: Int { lock.withLock { writes } }
    var mainDraftWrites: Int { lock.withLock { mainWrites } }

    override func set(_ value: Any?, forKey key: String) {
        if key == AirshipStore.draftKey, value is Data {
            lock.withLock {
                writes += 1
                if Thread.isMainThread { mainWrites += 1 }
            }
        }
        super.set(value, forKey: key)
    }
}

@MainActor private final class DraftRunner: CLIRunner {
    nonisolated let path: String? = nil
    var calls: [[String]] = []
    var startFailure: Envelope?
    var rejectRequestID = false
    var legacy = false
    var late = false
    var lateAgents = [("claude", "default")]
    var lateAccepts: [String]?
    var buildAccepts = ["agent", "lane"]
    var starts: [String: Int] = [:]
    var heldOptions: CheckedContinuation<Envelope, Never>?
    var holdOptions = false
    var heldStart: CheckedContinuation<Void, Never>?
    var holdStart = false

    static func models() -> JSONValue {
        .array([.object(["id": .string("alpha-large"), "label": .string("Alpha Large"), "efforts": .array([.string("low"), .string("high")])]),
                .object(["id": .string("alpha-small"), "label": .string("Alpha Small"), "efforts": .array([.string("low")])])])
    }

    static func agent(_ runtime: String, _ account: String) -> JSONValue {
        .object(["runtime": .string(runtime), "account": .string(runtime + ":" + account), "installed": .bool(true), "signed_in": .bool(true),
                 "default_model": .string("alpha-large"), "default_effort": .string("high"), "models": models()])
    }

    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(CLIArgs.full(args, host: host))
        func value(_ flag: String) -> String { args.firstIndex(of: flag).map { args[$0 + 1] } ?? "" }
        switch args.first {
        case "launch-options":
            if legacy { return .local("usage", "unknown command launch-options") }
            if holdOptions { return await withCheckedContinuation { heldOptions = $0 } }
            return .success(.object(["hosts": .array([
                .object(["host": .string("studio"), "reachable": .bool(true), "accepts": .array([.string("orchestrator"), .string("agent")]),
                         "agents": .array([Self.agent("claude", "default"), Self.agent("codex", "default"), Self.agent("codex", "work")]),
                         "last": .object(["cwd": .string("/workspace/project"), "runtime": .string("codex"), "account": .string("codex:work"), "model": .string("alpha-small"), "effort": .string("low")])]),
                .object(["host": .string("build-box"), "reachable": .bool(true), "accepts": .array(buildAccepts.map(JSONValue.string)), "agents": .array([Self.agent("claude", "default")]),
                         "last": .object(["cwd": .string("/srv/service"), "runtime": .string("claude"), "account": .string("claude:default")])]),
            ] + (late ? [.object(["host": .string("late-box"), "reachable": .bool(true), "accepts": lateAccepts.map { .array($0.map(JSONValue.string)) } ?? .null, "agents": .array(lateAgents.map { Self.agent($0.0, $0.1) }),
                                  "last": .object(["cwd": .string("/srv/late"), "runtime": .string("claude"), "account": .string("claude:default")])])] : []))]), command: "launch-options")
        case "projects":
            if legacy { return .local("usage", "unknown command projects") }
            return .success(.object(["projects": .array([
                .object(["host": .string("studio"), "path": .string("/workspace/project"), "name": .string("project"), "repository": .bool(true), "last_used": .number(Date().timeIntervalSince1970 - 60), "uses": .number(4)]),
                .object(["host": .string("build-box"), "path": .string("/srv/service"), "name": .string("service"), "repository": .bool(true), "last_used": .number(Date().timeIntervalSince1970 - 600), "uses": .number(2),
                         "last": .object(["runtime": .string("claude"), "account": .string("claude:default"), "model": .string("alpha-small")])]),
            ])]), command: "projects")
        case "accounts": return legacy ? .local("usage", "unknown command accounts") : .success(.object(["accounts": .array([])]), command: "accounts ls")
        case "models":
            return args.contains("defaults") ? .success(.object(["runtimes": .object([:])])) : .success(.object(["hosts": .array([.object(["id": .string(host ?? "studio"), "runtimes": .object(["claude": .object(["installed": .bool(true), "models": Self.models()])])])])]))
        case "restart": return .local("runtime_logged_out", "Sign in first")
        case "start":
            if rejectRequestID, args.contains("--request-id") {
                var failure = Envelope.local("usage", "unexpected argument --request-id")
                failure.error?.kind = "usage"
                return failure
            }
            if holdStart { await withCheckedContinuation { heldStart = $0 } }
            if let startFailure { return startFailure }
            let request = value("--request-id")
            starts[request, default: 0] += 1
            return .success(.object(["unit": .object(["host": .string(value("--host")), "name": .string("fresh-" + String(starts.count)), "role": .string(value("--role")), "runtime": .string(value("--runtime")),
                                                      "dir": .string(value("--cwd")), "activity": .string("starting"), "unit_id": .string("unit-" + request)])]))
        case "lane":
            if let startFailure { return startFailure }
            return .success(.object(["unit": .object(["host": .string(value("--host")), "name": .string("lane-1"), "role": .string("lane"), "activity": .string("starting"), "unit_id": .string("lane-unit")])]))
        default: return .success()
        }
    }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached jobs") }
}

@main struct SessionDraftHarness {
    @MainActor fileprivate static func fresh(_ runner: DraftRunner, _ prefs: UserDefaults) async -> AirshipStore {
        let store = AirshipStore(env: [:], runner: runner, preferences: prefs)
        store.inventory = [InventoryHost(id: "studio", local: true), InventoryHost(id: "build-box")]
        store.frames["studio"] = HostStatus(id: "studio", reachable: true, units: [])
        store.frames["build-box"] = HostStatus(id: "build-box", reachable: true, units: [Unit(name: "worker", role: "lane", activity: "working", dir: "/workspace/.airship/worktrees/project/worker")])
        store.refreshLaunchCatalog(force: true)
        await store.launchCatalog.settle()
        return store
    }

    @MainActor private static func machines(_ prefs: UserDefaults, _ check: (Bool, String) -> Void) async throws {
        func reset(_ store: AirshipStore) { store.closeTerminal(); store.pendingSession = nil; ShellState.shared.selection = nil; prefs.removeObject(forKey: AirshipStore.draftKey) }
        func onHost(_ host: String, _ store: AirshipStore) { Palette.commands(store).first { $0.id == "new-on-" + host }?.run() }
        let runner = DraftRunner()
        let store = await fresh(runner, prefs)
        defer { reset(store); store.shutdown() }
        reset(store)
        let settled = runner.calls.count
        onHost("build-box", store)
        check(store.pendingSession?.target == LaunchTarget(host: "build-box", cwd: "/srv/service", runtime: "claude", account: "claude:default"),
              "New on a machine with no draft opens in that machine's own last folder and agent")
        check(runner.calls.count == settled, "New on a machine opens from the cached catalog without a remote call")

        store.inventory += [InventoryHost(id: "lane-box", accepts: ["lane"]), InventoryHost(id: "late-box")]
        store.frames["lane-box"] = HostStatus(id: "lane-box", reachable: true, units: [])
        store.frames["late-box"] = HostStatus(id: "late-box", reachable: true, units: [])
        func entry(_ host: String) -> AMenuItem? { HostMenu.items(host, store).first { $0.title == "New Thread Here" } }
        check(entry("lane-box")?.disabledReason != nil && entry("late-box")?.disabledReason == nil, "Only a machine that refuses threads disables New Thread Here")
        let offered = Set(Palette.commands(store).map(\.id))
        check(offered.contains("new-on-late-box") && !offered.contains("new-on-lane-box"), "The palette offers New on every machine that accepts threads")
        reset(store); store.beginNew(host: "lane-box")
        let refused = store.pendingSession!
        refused.text = "Review the project"
        await store.launchDraft(refused)
        check(refused.target.host == "lane-box" && refused.failure?.code == "not_accepting" && refused.text == "Review the project" && !refused.busy && !runner.calls.contains { $0.first == "start" },
              "A machine that accepts only lanes is never asked to start a thread and the draft is kept")

        for edited in [false, true] {
            runner.late = false
            let store = await fresh(runner, prefs)
            store.inventory.append(InventoryHost(id: "late-box"))
            store.frames["late-box"] = HostStatus(id: "late-box", reachable: true, units: [])
            reset(store)
            if edited { store.beginNew(); store.pendingSession?.text = "Keep me" }
            onHost("late-box", store)
            let draft = store.pendingSession!
            check(draft.target.host == "late-box" && draft.target.cwd == "~", "A machine the catalog has not listed yet is kept instead of swapped for the default")
            runner.late = true
            store.refreshLaunchCatalog(force: true)
            for _ in 0..<500 where draft.target.cwd == "~" { try await Task.sleep(for: .milliseconds(2)) }
            check(draft.target.host == "late-box" && draft.target.cwd == "/srv/late" && draft.target.runtime == "claude" && draft.target.account == "claude:default" && draft.text == (edited ? "Keep me" : ""),
                  "Once the catalog lists that machine the draft takes its folder and agent")
            reset(store); store.shutdown()
        }
        try await unconfirmed(prefs, check)
    }

    @MainActor private static func unconfirmed(_ prefs: UserDefaults, _ check: (Bool, String) -> Void) async throws {
        func lateStore(_ runner: DraftRunner) async -> AirshipStore {
            prefs.removeObject(forKey: AirshipStore.draftKey)
            let store = await fresh(runner, prefs)
            store.inventory.append(InventoryHost(id: "late-box"))
            store.frames["late-box"] = HostStatus(id: "late-box", reachable: true, units: [])
            return store
        }
        func list(_ runner: DraftRunner, _ store: AirshipStore, late: Bool = true) async throws {
            runner.late = late
            store.refreshLaunchCatalog(force: true)
            await store.launchCatalog.settle()
            try await Task.sleep(for: .milliseconds(20))
        }
        func starts(_ runner: DraftRunner) -> [[String]] { runner.calls.filter { $0.first == "start" } }

        for agents in [[("claude", "default")], [("codex", "default"), ("codex", "work")]] {
            for reopen in [false, true] {
                let runner = DraftRunner(); runner.lateAgents = agents; runner.lateAccepts = ["agent"]
                let store = await lateStore(runner)
                store.beginNew(); store.beginNew(host: "late-box")
                var draft = store.pendingSession!
                draft.text = "Review the project"
                runner.startFailure = .local("timeout", "The CLI timed out")
                await store.launchDraft(draft)
                let sent = draft.target
                check(sent.runtime == "codex" && draft.unconfirmed, "A start on an unlisted machine can end unconfirmed")
                try await list(runner, store)
                if reopen { store.closeTerminal(); store.beginNew(); draft = store.pendingSession! }
                store.beginNew(host: "late-box")
                check(store.pendingSession === draft && draft.target == sent, "Listing the machine leaves an unconfirmed draft as it was sent")
                runner.startFailure = nil
                await store.launchDraft(draft)
                check(starts(runner).count == 2 && starts(runner)[0] == starts(runner)[1] && draft.opened != nil, "The retry repeats the whole start and its request id after the machine appears")
                store.closeTerminal(); store.shutdown()
            }
        }

        let runner = DraftRunner(); runner.lateAgents = [("codex", "default"), ("codex", "work")]
        let store = await lateStore(runner)
        store.beginNew(); store.beginNew(host: "late-box")
        let edited = store.pendingSession!
        runner.startFailure = .local("timeout", "The CLI timed out")
        await store.launchDraft(edited, terminal: true)
        await store.retryLaunch(edited)?.value
        check(starts(runner).count == 2 && starts(runner)[0] == starts(runner)[1] && edited.attempt?.terminal == true, "Retry repeats an unconfirmed Terminal start that has no text")
        try await list(runner, store)
        let firstID = edited.requestID
        store.editDraft(edited) { $0.account = "codex:default" }
        await store.launchDraft(edited, terminal: true)
        check(edited.requestID != firstID && starts(runner).last?.contains("--account") == true, "Choosing an account after an unconfirmed start is a new request that names it")
        runner.lateAccepts = ["lane"]
        try await list(runner, store)
        let sentCount = starts(runner).count
        check(!store.canRetry(edited) && store.threadBlock("late-box") != nil && store.retryLaunch(edited) == nil, "Retry is unavailable on a machine that stopped accepting threads")
        await store.launchDraft(edited, terminal: true)
        check(edited.unconfirmed && starts(runner).count == sentCount, "A refusal never hides that an earlier start is unconfirmed")
        store.pendingSession = nil; prefs.removeObject(forKey: AirshipStore.draftKey)

        runner.startFailure = nil; runner.lateAccepts = nil
        try await list(runner, store)
        store.beginNew(host: "late-box")
        let orphan = store.pendingSession!
        orphan.text = "Keep me here"
        let chosen = orphan.target
        store.inventory.removeAll { $0.id == "late-box" }; store.frames.removeValue(forKey: "late-box")
        try await list(runner, store, late: false)
        check(orphan.target == chosen, "A removed machine never moves its draft to another machine")
        await store.launchDraft(orphan)
        check(orphan.failure?.code == "host_removed" && starts(runner).count == sentCount && orphan.text == "Keep me here", "A draft on a removed machine is refused and kept")
        store.closeTerminal(); store.beginNew()
        check(store.pendingSession?.target == chosen, "Reopening a draft on a removed machine keeps its choice")
        store.beginNew(host: "build-box")
        check(store.pendingSession?.target.host == "build-box" && store.pendingSession?.target.cwd == "/srv/service" && store.pendingSession?.failure == nil, "Choosing another machine moves the draft")
        store.pendingSession = nil; store.shutdown()

        for reopen in [false, true] {
            let runner = DraftRunner()
            let store = await lateStore(runner)
            store.beginNew(host: "late-box")
            store.editDraft(store.pendingSession!) { $0.model = "alpha-small" }
            if reopen { store.closeTerminal(); store.beginNew() }
            try await list(runner, store)
            check(store.pendingSession?.target.cwd == "/srv/late" && store.pendingSession?.target.model == "alpha-small", "Changing the model or reopening still takes the machine's folder once it is listed")
            store.pendingSession = nil; store.shutdown()
        }
        prefs.removeObject(forKey: AirshipStore.draftKey)
    }

    @MainActor private static func persistence(_ check: (Bool, String) -> Void) async {
        let suite = "new-thread-" + UUID().uuidString
        let prefs = DraftPreferences(suiteName: suite)!
        defer { prefs.removePersistentDomain(forName: suite) }
        let runner = DraftRunner()
        let store = await fresh(runner, prefs)
        store.beginNew()
        let draft = store.pendingSession!
        store.newDrafts.delay = .zero
        for _ in 0..<200 { draft.text += "a" }
        check(prefs.draftWrites == 0, "Typing does not write preferences synchronously")
        await store.newDrafts.settle()
        check(prefs.draftWrites == 1 && store.savedDraft()?.text == draft.text, "One typing burst writes one complete draft")
        print("New thread: 200 edits, \(prefs.draftWrites) write, \(prefs.mainDraftWrites) on the main thread")

        draft.text += "!"
        store.closeTerminal()
        store.beginNew()
        let next = store.pendingSession!
        check(next.text == draft.text && prefs.draftWrites == 2, "An immediate switch flushes the final character once")
        draft.text = "Detached editor"
        next.text += "?"
        store.shutdown()
        let restored = AirshipStore(env: [:], runner: runner, preferences: prefs).savedDraft()
        check(restored?.text == next.text && prefs.mainDraftWrites == 0, "Quit drains the last edit and all saves run off the main thread")
    }

    @MainActor private static func delayedCompletion(_ check: (Bool, String) -> Void) async {
        enum Edit { case open, closed, unconfirmed, inPlace }
        for edit in [Edit.open, .closed, .unconfirmed, .inPlace] {
            let suite = "held-start-" + UUID().uuidString
            let prefs = UserDefaults(suiteName: suite)!
            defer { prefs.removePersistentDomain(forName: suite) }
            let runner = DraftRunner()
            let store = await fresh(runner, prefs)
            store.beginNew()
            let first = store.pendingSession!
            first.text = "First request"
            runner.holdStart = true
            let start = store.beginLaunch(first)
            for _ in 0..<200 where runner.heldStart == nil { await Task.yield() }
            check(runner.heldStart != nil && store.savedDraft()?.requestID == first.requestID, "Start persists the retry before the CLI returns")
            if edit != .inPlace { store.closeTerminal(); store.beginNew() }
            let second = store.pendingSession!
            if edit != .inPlace { store.editDraft(second) { $0.cwd = "/workspace/changed" } }
            store.newDrafts.delay = .seconds(60)
            second.attach([URL(fileURLWithPath: "/synthetic/later.md")])
            second.text = "Next request\n  "
            runner.holdStart = false
            if edit == .unconfirmed {
                runner.startFailure = .local("timeout", "The CLI timed out")
                await store.launchDraft(second)
                runner.startFailure = nil
            }
            if edit == .closed || edit == .unconfirmed { store.closeTerminal() }
            let originalID = first.requestID
            runner.heldStart?.resume(); runner.heldStart = nil
            await start?.value

            let relaunched = await fresh(runner, prefs)
            relaunched.beginNew()
            let recovered = relaunched.pendingSession!
            check(recovered.text == second.text && recovered.attachments == second.attachments && recovered.target == second.target,
                  "A late success preserves the next draft through relaunch whether still open or already closed")
            check(first.opened != nil && recovered.requestID != originalID && (edit == .inPlace || store.terminal == nil),
                  "Relaunch cannot retry the completed request and the older response leaves selection alone")
            if edit == .unconfirmed {
                check(recovered.requestID == second.requestID && recovered.attempt != nil && recovered.attempt == second.attempt,
                      "The next unconfirmed start keeps its own retry identity")
            } else {
                check(recovered.attempt == nil, "Relaunch releases the completed attempt")
            }
            if edit == .open {
                check(store.pendingSession === second && second.requestID != first.requestID && second.attempt == nil,
                      "A pending edit is saved with its running request released")
            }
            store.shutdown()
            relaunched.shutdown()
        }
    }
    @MainActor private static func accounts(_ prefs: UserDefaults, _ check: (Bool, String) -> Void) async {
        let runner = DraftRunner()
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: runner, preferences: prefs)
        defer { store.shutdown() }
        store.inventory = [InventoryHost(id: "build-box"), InventoryHost(id: "studio", local: true), InventoryHost(id: "test-box")]
        let draft = ThreadDraft(LaunchTarget(host: "build-box", runtime: "claude"))
        store.settingsModelHost = "studio"
        store.openAccounts(host: draft.target.host)
        check(store.settingsOpen && store.settingsTab == "Accounts" && store.accountsHost == "build-box", "A draft opens Accounts on its machine")
        store.openAccounts(host: "test-box")
        check(store.accountsHost == "test-box" && store.settingsModelHost == "studio", "An open Accounts pane follows the picker without rerouting Defaults")
        store.settingsAccountHost = "studio"
        store.openAccounts(host: "test-box")
        check(store.accountsHost == "test-box" && runner.calls.isEmpty, "Reopening the same target overrides a manual machine choice immediately")
        store.settingsOpen = false
        check(store.accountsHost == "studio", "A later unscoped visit starts on the local machine")

        let unit = Unit(name: "planner", unit_id: "unit-1", account: "claude:default")
        let failure = await store.switchAccount(unit, to: "claude:team", host: draft.target.host)
        let attempted = ["restart", "unit-1", "--account", "team", "--host", "build-box", "--json"]
        check(runner.calls == [attempted] && failure?.result.code == "runtime_logged_out", "Switching restarts the remote unit under the selected account once")
        check(failure?.command == "airship " + Shell.join(attempted), "The copyable failure repeats the destination and machine of the attempted switch")
    }

    @MainActor static func main() async throws {
        var checks = 0
        func check(_ value: @autoclosure () -> Bool, _ label: String) { precondition(value(), label); checks += 1 }
        func option(_ call: [String]?, _ flag: String) -> String? { call.flatMap { call in call.firstIndex(of: flag).map { call[$0 + 1] } } }
        await persistence { check($0, $1) }
        await delayedCompletion { check($0, $1) }
        let suite = "session-draft-harness-" + UUID().uuidString
        let prefs = UserDefaults(suiteName: suite)!
        defer { prefs.removePersistentDomain(forName: suite) }
        let runner = DraftRunner()
        let store = await fresh(runner, prefs)
        ShellState.shared.selection = .unit(host: "build-box", name: "worker")
        let reads = runner.calls.count
        store.launchCatalog.cancel()
        runner.holdOptions = true
        store.beginNew()
        let draft = store.pendingSession!
        check(draft.target == LaunchTarget(host: "studio", cwd: "/workspace/project", runtime: "codex", account: "codex:work", model: "alpha-small", effort: "low"), "New is prefilled from the cached last configuration before any read returns")
        check(!runner.calls.dropFirst(reads).contains { ["start", "stop", "send", "wait", "config"].contains($0.first ?? "") }, "New starts nothing and waits on nothing")
        runner.holdOptions = false
        runner.heldOptions?.resume(returning: .success()); runner.heldOptions = nil
        draft.text = "Review the project"
        store.beginNew()
        check(store.pendingSession === draft && draft.text == "Review the project", "Repeated New keeps one draft and its text")
        check(ShellActions.enabled(.sessionNext, store) && ShellActions.enabled(.pickWhere, store) && ShellActions.enabled(.pickModel, store) && ShellActions.enabled(.chatSend, store) && ShellActions.enabled(.chatMode, store), "Draft shortcuts need no terminal")
        check(Palette.commands(store).contains { $0.id == "new-thread" } && Palette.commands(store).contains { $0.id == "new-in-build-box:/srv/service" }, "The palette starts threads in indexed projects")

        store.editDraft(draft) { $0.host = "build-box"; $0.cwd = "/srv/service" }
        check(draft.target.runtime == "claude" && draft.target.account == "claude:default" && draft.target.model == "alpha-small" && draft.target.cwd == "/srv/service", "Changing machine repairs the agent locally and keeps the rest")
        store.editDraft(draft) { $0.model = "alpha-large"; $0.effort = "high" }
        check(draft.target.model == "alpha-large" && draft.target.effort == "high", "Model and effort are plain fields")
        check(prefs.data(forKey: AirshipStore.draftKey) != nil, "Draft choices and text persist")
        store.closeTerminal(); store.beginNew()
        let reopened = store.pendingSession!
        check(reopened !== draft && reopened.text == "Review the project" && reopened.target == draft.target, "Close and New restore the unsent draft whole")
        check(reopened.requestID != draft.requestID, "A new draft has its own request id")
        store.beginNew(host: "studio", folder: "/workspace/other")
        check(store.pendingSession === reopened && reopened.target.host == "studio" && reopened.target.cwd == "/workspace/other" && reopened.text == "Review the project", "New in a folder retargets the open draft and keeps its text")
        func newHere(_ host: String) { HostMenu.items(host, store).first { $0.title == "New Thread Here" }?.action() }
        store.editDraft(reopened) { $0.worktree = true }
        newHere("studio")
        check(store.pendingSession === reopened && reopened.target.cwd == "/workspace/other" && reopened.target.worktree, "New on the open draft's own machine leaves its folder alone")
        let settled = runner.calls.count
        newHere("build-box")
        check(store.pendingSession === reopened && reopened.target.host == "build-box" && reopened.target.cwd == "/srv/service" && !reopened.target.worktree && reopened.text == "Review the project",
              "New on another machine moves the open draft to that machine's own folder and keeps its text")
        check(!runner.calls.dropFirst(settled).contains { ["start", "stop", "send", "wait", "config"].contains($0.first ?? "") }, "New on a machine starts nothing and waits on nothing")
        reopened.attach([URL(fileURLWithPath: "/synthetic/brief.md")])
        store.closeTerminal(); newHere("studio")
        let moved = store.pendingSession!
        check(moved !== reopened && moved.text == "Review the project" && moved.attachments.map(\.path) == ["/synthetic/brief.md"] && moved.target.host == "studio" && moved.target.cwd == "/workspace/project",
              "New on another machine restores the unsent draft that was left and moves it to that machine's own folder")
        store.editDraft(moved) { $0.cwd = "/workspace/other"; $0.worktree = true }
        store.closeTerminal(); newHere("studio")
        let restored = store.pendingSession!
        check(restored !== moved && restored.target == moved.target && restored.text == "Review the project" && restored.attachments.map(\.path) == ["/synthetic/brief.md"], "New on the left draft's own machine restores it whole")
        restored.attachments = []
        store.beginNew(host: "studio", folder: "/workspace/other")
        check(!store.folderAllowed("/workspace/.airship/worktrees/project/worker", host: "build-box") && store.folderAllowed("/workspace/project", host: "studio"), "Managed worktrees are never offered as project folders")
        check(store.launchRole("studio") == "orchestrator" && store.launchRole("build-box") == "agent", "The role follows what the machine accepts")
        store.editDraft(restored) { $0.runtime = "codex" }
        check(restored.target.account == "codex:work" && restored.target.model == "alpha-large", "Changing agent picks the last used account and keeps a shared model")

        runner.startFailure = .local("no_capacity", "No capacity", hint: "Choose another machine")
        let initial = store.beginLaunch(restored)
        check(restored.busy && restored.pendingText == restored.text && store.beginLaunch(restored) == nil, "The prompt is visible synchronously and a second Return cannot start again")
        await initial?.value
        check(restored.pendingText == restored.text && restored.pendingLabel == "Not sent", "The failed row keeps the exact prompt and a failure caption")
        check(restored.failure?.code == "no_capacity" && restored.opened == nil && restored.text == "Review the project" && store.pendingSession === restored && !restored.busy, "A failed start keeps the draft, text and selection")
        let failed = runner.calls.last { $0.first == "start" }
        runner.startFailure = .local("timeout", "The CLI timed out")
        await store.launchDraft(restored)
        check(restored.failure?.code == "timeout" && restored.opened == nil && restored.pendingLabel == "Start unconfirmed", "A slow start stays retryable without claiming failure")
        let relaunched = AirshipStore(env: [:], runner: runner, preferences: prefs).savedDraft()
        check(relaunched?.requestID == restored.requestID && relaunched?.attempt == restored.attempt && relaunched?.text == restored.text, "Quitting after an unconfirmed start keeps the request it already sent")
        store.closeTerminal(); store.beginNew()
        let recovered = store.pendingSession!
        check(recovered !== restored && recovered.requestID == restored.requestID && recovered.attempt == restored.attempt, "A reopened unconfirmed draft retries the same request")
        store.pendingSession = restored
        runner.startFailure = nil
        let beforeStart = runner.calls.count
        await store.launchDraft(restored)
        await store.launchCatalog.settle()
        check(runner.calls.dropFirst(beforeStart).filter { ["launch-options", "projects", "accounts"].contains($0.first ?? "") }.isEmpty, "Opening chat does not race the first transcript with catalog reads")
        let accepted = runner.calls.last { $0.first == "start" }
        check(option(failed, "--request-id") == restored.requestID && option(accepted, "--request-id") == restored.requestID, "Every retry repeats the draft's request id")
        check(option(accepted, "--prompt") == "Review the project" && option(accepted, "--account") == "work" && option(accepted, "--role") == "orchestrator" && accepted?.contains("--idle") == false, "Start carries the prompt, account and role in one command")
        check(!runner.calls.contains { ["send", "wait", "operation", "config"].contains($0.first ?? "") }, "Launch is a single start with no follow-up commands")
        let target = restored.opened!
        check(store.terminal == target && store.pendingSession == nil && store.unitForDisplay(target)?.unit_id == "unit-" + restored.requestID && store.terminalModes[target.id] == nil, "The returned thread opens at once in the default thread mode")
        let launched = store.unitForDisplay(target)
        let history = store.chat.history
        check(history.items.isEmpty && store.chat.startingPrompt(launched)?.text == restored.text, "Chat inherits one pending prompt without inventing a native event")
        let prompt = history.launchPrompt!
        let early = prompt.deadline - .seconds(1)
        check(prompt.inGracePeriod(activity: "starting", blocked: nil, now: early), "Ordinary startup briefly suppresses redundant status")
        check(!prompt.inGracePeriod(activity: "starting", blocked: "permission", now: early), "A startup dialog shows immediately")
        check(!prompt.inGracePeriod(activity: "needs_you", blocked: nil, now: early), "An input request bypasses the grace period")
        check(!prompt.inGracePeriod(activity: "starting", blocked: nil, now: prompt.deadline), "Waiting status returns even without a native user row")
        var replacement = launched
        replacement?.launch_id = "different-launch"
        check(store.chat.startingPrompt(replacement) == nil, "A different launch cannot inherit a pending prompt")
        history.reconcile(TranscriptPage(events: []))
        history.apply([TranscriptEvent(id: "notice", kind: "notice", text: "Session started")])
        check(store.chat.startingPrompt(launched)?.text == restored.text, "Empty pages and notices keep the pending prompt")
        let user = TranscriptEvent(id: "first", kind: "user", text: restored.text)
        history.apply([user])
        history.reconcile(TranscriptPage(events: [user]))
        check(store.chat.startingPrompt(launched) == nil && history.items.map(\.id) == ["first"], "The first native user event replaces the pending row once")
        check(store.canCompose(target) && store.chat.draft.isEmpty, "The thread composer is ready and empty after the prompt was delivered")
        check(prefs.data(forKey: AirshipStore.draftKey) == nil && store.launchCatalog.snapshot.last == restored.target, "A started draft is cleared and its configuration becomes the default")
        await store.launchDraft(restored)
        check(runner.calls.filter { $0.first == "start" }.count == 3, "A launched draft cannot start again")

        await store.launchCatalog.settle()
        store.closeTerminal(); ShellState.shared.selection = nil; store.beginNew()
        let command = store.pendingSession!
        check(command.target == restored.target && command.text.isEmpty, "The next New repeats the last configuration with an empty prompt")
        command.text = "/review now"
        await store.launchDraft(command)
        check(store.chat.history.launchPrompt == nil, "Idle launches never echo unsent drafts")
        let idle = runner.calls.last { $0.first == "start" }
        check(idle?.contains("--idle") == true && idle?.contains("--prompt") == false && store.chat.draft == "/review now" && command.opened.map { !store.showsTerminal($0) } == true, "A slash command starts idle and waits in the thread composer")

        store.closeTerminal(); ShellState.shared.selection = nil; store.beginNew()
        let attached = store.pendingSession!
        attached.text = "Read the attached notes"
        attached.attachments = [URL(fileURLWithPath: "/synthetic/notes.md")]
        await store.launchDraft(attached)
        let quiet = runner.calls.last { $0.first == "start" }
        check(quiet?.contains("--idle") == true && store.chat.draft == "Read the attached notes" && !runner.calls.contains { $0.first == "send" }, "Attachments start idle, keep the text and never send on their own")

        store.closeTerminal(); ShellState.shared.selection = nil; store.beginNew()
        let terminal = store.pendingSession!
        await store.launchDraft(terminal, terminal: true)
        check(terminal.opened.map { store.showsTerminal($0) } == true && runner.calls.last { $0.first == "start" }?.contains("--idle") == true, "Start in Terminal needs no prompt")

        store.closeTerminal(); ShellState.shared.selection = nil; store.beginNew(lane: true)
        let lane = store.pendingSession!
        store.framework.roles = [Role(name: "review", ref: RoleRef(type: "number", pattern: "[0-9]+"))]
        lane.lane = LaneChoice(role: "review", ref: " 42 ")
        lane.text = "Kept beside the lane"
        store.editDraft(lane) { $0.host = "build-box" }
        runner.buildAccepts = ["lane"]
        store.refreshLaunchCatalog(force: true)
        await store.launchCatalog.settle()
        check(store.canStartLane(lane), "A valid reference enables Start lane on a connected lane machine")
        store.frames["build-box"]?.reachable = false
        check(!store.canStartLane(lane), "Disconnect disables Start lane")
        await store.startLane(lane)
        check(!runner.calls.contains { $0.first == "lane" }, "Submission rechecks connectivity")
        store.frames["build-box"]?.reachable = true
        check(store.canStartLane(lane) && lane.lane?.ref == " 42 ", "Reconnect enables Start lane without editing the reference")
        runner.startFailure = .local("no_capacity", "No free slots")
        await store.startLane(lane)
        let firstLane = runner.calls.last { $0.first == "lane" }, threads = runner.calls.filter { $0.first == "start" }.count
        lane.lane = nil
        check(store.threadBlock("build-box") != nil && store.canRetry(lane), "A lane can be retried on a machine that takes only lanes")
        runner.startFailure = nil
        await store.retryLaunch(lane)?.value
        let laneCall = runner.calls.last { $0.first == "lane" }
        check(laneCall == firstLane && runner.calls.filter { $0.first == "lane" }.count == 2 && runner.calls.filter { $0.first == "start" }.count == threads, "Retry after a failed lane start repeats the lane request and starts no thread")
        runner.buildAccepts = ["agent", "lane"]
        check(laneCall.map { Array($0.prefix(3)) } == ["lane", "review", "42"] && lane.opened?.target == "lane-1", "Start as lane dispatches the framework role with a trimmed reference")

        let unit = Unit(name: "fresh-1", role: "orchestrator", runtime: "codex", activity: "idle", dir: "/workspace/other")
        store.frames["studio"]?.units = [unit]
        ShellState.shared.selection = .unit(host: "studio", name: "fresh-1")
        store.closeTerminal(); store.beginNew()
        check(store.pendingSession?.target.host == "studio" && store.pendingSession?.target.cwd == "/workspace/other", "New from a selected thread inherits its machine and folder")
        store.closeTerminal(); ShellState.shared.selection = nil

        store.beginNew(host: "studio", folder: "/workspace/project")
        let edited = store.pendingSession!
        edited.text = "First wording"
        runner.startFailure = .local("timeout", "The CLI timed out")
        await store.launchDraft(edited)
        let firstID = edited.requestID
        await store.launchDraft(edited)
        check(edited.requestID == firstID && option(runner.calls.last { $0.first == "start" }, "--request-id") == firstID, "An unchanged retry after an unknown outcome repeats the request id")
        edited.text = "Second wording"
        await store.launchDraft(edited)
        let secondID = edited.requestID
        check(secondID != firstID && option(runner.calls.last { $0.first == "start" }, "--request-id") == secondID, "An edited prompt after an unknown outcome is a new request")
        store.editDraft(edited) { $0.model = "alpha-small"; $0.effort = "low" }
        runner.startFailure = nil
        await store.launchDraft(edited)
        let rotated = runner.calls.last { $0.first == "start" }
        check(option(rotated, "--request-id") != secondID && option(rotated, "--request-id") != firstID && option(rotated, "--prompt") == "Second wording" && option(rotated, "--model") == "alpha-small"
              && store.unitForDisplay(edited.opened!)?.unit_id == "unit-" + edited.requestID, "Changed options start the edited request instead of returning the earlier session")

        store.closeTerminal(); ShellState.shared.selection = nil; store.beginNew()
        let unsure = store.pendingSession!
        unsure.text = "/plan one"
        runner.startFailure = .local("timeout", "The CLI timed out")
        await store.launchDraft(unsure)
        let idleID = unsure.requestID
        store.closeTerminal(); store.beginNew()
        let retried = store.pendingSession!
        await store.launchDraft(retried)
        check(retried !== unsure && retried.requestID == idleID, "An unchanged idle start repeats its request after the draft is reopened")
        retried.text = "/plan two"
        await store.launchDraft(retried)
        let retexted = retried.requestID
        retried.attach([URL(fileURLWithPath: "/synthetic/plan.md")])
        await store.launchDraft(retried)
        let refiled = retried.requestID
        await store.launchDraft(retried, terminal: true)
        check(Set([idleID, retexted, refiled, retried.requestID]).count == 4, "Changed text, files or terminal choice make an idle start a new request")
        retried.attachments = []
        runner.startFailure = nil; runner.holdStart = true
        let running = Task { await store.launchDraft(retried) }
        for _ in 0..<200 where runner.heldStart == nil { await Task.yield() }
        store.closeTerminal(); store.beginNew()
        let copy = store.pendingSession!
        check(copy !== retried && copy.requestID == retried.requestID, "A draft reopened during its start keeps the running request")
        runner.holdStart = false
        runner.heldStart?.resume(); runner.heldStart = nil
        await running.value
        let savedCopy = AirshipStore(env: [:], runner: runner, preferences: prefs).savedDraft()
        check(retried.opened != nil && copy.opened == nil && copy.requestID != retried.requestID && copy.attempt == nil && savedCopy?.text == copy.text && savedCopy?.requestID == nil, "A start that succeeds releases its request from the reopened draft")
        store.pendingSession = nil; prefs.removeObject(forKey: AirshipStore.draftKey)

        let notes = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory()).appendingPathComponent("session-draft-notes-" + UUID().uuidString + ".md")
        try Data("synthetic notes".utf8).write(to: notes)
        defer { try? FileManager.default.removeItem(at: notes) }
        store.closeTerminal(); ShellState.shared.selection = nil; store.beginNew()
        let parked = store.pendingSession!
        parked.text = "Keep these files"; parked.attach([notes])
        for page in SidebarPage.allCases {
            let prior = store.pendingSession
            ShellState.shared.activate(RowID.page(page).key, store, focusTerminal: false)
            check(store.pendingSession == nil && ShellState.shared.shownKey(store) == RowID.page(page).key, "Activating a page dismisses the new-thread draft")
            store.beginNew()
            check(store.pendingSession !== prior && store.pendingSession?.text == "Keep these files" &&
                  store.pendingSession?.attachments.map(\.path) == [notes.path], "New restores text and staged files after visiting a page")
        }
        let staged = store.pendingSession!
        runner.holdStart = true
        let flight = Task { await store.launchDraft(staged) }
        for _ in 0..<200 where runner.heldStart == nil { await Task.yield() }
        store.openTerminal("studio", "fresh-1", unit: unit)
        check(store.pendingSession == nil && runner.heldStart != nil, "The user can leave a draft while its start is in flight")
        runner.holdStart = false
        runner.heldStart?.resume(); runner.heldStart = nil
        await flight.value
        let away = staged.opened!
        let scope = "studio|unit:unit-" + staged.requestID
        check(store.terminal?.target == "fresh-1" && store.chat.attachments(for: away, scope: scope).map(\.path) == [notes.path], "Files staged on a draft the user left are attached to the new thread's chat draft")
        check(store.toast?.message.contains("1 file kept in the chat draft of " + away.title) == true && store.toast?.error == false && store.terminalModes[away.id] == false, "The kept files are announced and the thread opens in chat")
        check(!runner.calls.contains { $0.first == "send" || $0.first == "upload" }, "Staged files are never sent or uploaded on their own")
        store.closeTerminal(); ShellState.shared.selection = nil; store.beginNew()
        let leaving = store.pendingSession!
        leaving.attach([notes])
        runner.holdStart = true
        let terminalFlight = Task { await store.launchDraft(leaving, terminal: true) }
        for _ in 0..<200 where runner.heldStart == nil { await Task.yield() }
        store.openTerminal("studio", "fresh-1", unit: unit)
        check(runner.heldStart != nil, "The user can leave a Terminal start while it is in flight")
        runner.holdStart = false
        runner.heldStart?.resume(); runner.heldStart = nil
        await terminalFlight.value
        let left = leaving.opened!
        check(store.terminal?.target == "fresh-1" && store.showsTerminal(left) && store.toast?.hint == StagedFiles.hint(terminal: true),
              "A Terminal start the user left still opens in Terminal, and the kept files say to switch to chat")
        store.toast = nil
        store.deliver([notes], draft: nil, target: away)
        check(store.toast?.error == true && store.toast?.message.contains("not added to " + away.title) == true && store.chat.attachments(for: away, scope: scope).count == 1 && store.fileTransfers.isEmpty,
              "A drop whose thread is no longer shown is reported and never lands on the thread shown now")
        store.closeTerminal(); ShellState.shared.selection = nil; store.beginNew()
        let dropped = store.pendingSession!
        store.deliver([notes], draft: dropped, target: nil)
        check(dropped.attachments.map(\.path) == [notes.path], "A drop made on a draft is staged on that draft once its files load")
        dropped.attachments = []; store.saveNewDraft(dropped)
        var typedPaths: [String] = []
        var mounted: TerminalDropSurface?
        store.fileDrops.surface = { _ in mounted }
        var resumeMount: CheckedContinuation<Void, Never>?
        store.fileDrops.waitForMount = { await withCheckedContinuation { resumeMount = $0 } }
        dropped.attach([notes])
        await store.launchDraft(dropped, terminal: true)
        let typed = dropped.opened!
        check(store.showsTerminal(typed) && typedPaths.isEmpty && store.fileTransfers[typed.id]?.busy == true && store.fileTransfers[typed.id]?.failed == false,
              "Files staged for a Terminal start wait for the terminal to mount instead of being typed into nothing")
        for _ in 0..<200 where resumeMount == nil { await Task.yield() }
        mounted = TerminalDropSurface(attachment: store.terminalAttachment(typed)) { typedPaths.append($0); return true }
        store.closeTerminal()
        resumeMount?.resume()
        for _ in 0..<200 where store.fileTransfers[typed.id]?.failed != true { await Task.yield() }
        check(typedPaths.isEmpty && store.fileTransfers[typed.id]?.failed == true && store.fileTransfers[typed.id]?.command == Shell.join([notes.path]) && store.fileTransfers[typed.id]?.copyLabel == "Copy paths",
              "Files that could not be typed stay visible as copyable paths")
        ShellState.shared.selection = nil
        store.closeTerminal(); ShellState.shared.selection = nil

        await accounts(prefs) { check($0, $1) }
        try await machines(prefs) { check($0, $1) }

        let old = DraftRunner(); old.rejectRequestID = true
        let oldStore = await fresh(old, prefs)
        oldStore.beginNew(host: "studio", folder: "/workspace/project")
        let fallback = oldStore.pendingSession!
        fallback.text = "Older service"
        await oldStore.launchDraft(fallback)
        let attempts = old.calls.filter { $0.first == "start" }
        check(attempts.count == 2 && attempts[0].contains("--request-id") && !attempts[1].contains("--request-id") && fallback.opened != nil, "A service without request ids is retried once without one")
        oldStore.shutdown()

        let legacy = DraftRunner(); legacy.legacy = true
        let legacyStore = await fresh(legacy, prefs)
        legacyStore.beginNew(host: "studio", folder: "/workspace/project")
        let plain = legacyStore.pendingSession!
        check(plain.target.runtime == "claude" && legacyStore.launchCatalog.projects.isEmpty, "A service without launch-options still offers its runtimes")
        plain.text = "Legacy start"
        await legacyStore.launchDraft(plain)
        check(plain.opened != nil && legacy.calls.last { $0.first == "start" }?.contains("--account") == false, "A single account is never named")
        legacyStore.shutdown()

        let offline = DraftRunner()
        let offlineStore = await fresh(offline, prefs)
        offlineStore.frames["studio"]?.reachable = false
        offlineStore.beginNew(host: "studio", folder: "/workspace/project")
        let fenced = offlineStore.pendingSession!
        fenced.text = "Keep me"
        await offlineStore.launchDraft(fenced)
        check(!offline.calls.contains { $0.first == "start" } && fenced.text == "Keep me", "An unreachable machine is never asked to start")
        offlineStore.shutdown()

        let mock = AirshipStore(env: ["AIRSHIP_MOCK": "1"], preferences: prefs)
        let before = prefs.dictionaryRepresentation().keys.sorted()
        mock.beginNew()
        mock.pendingSession?.text = "Synthetic"
        mock.saveNewDraft(mock.pendingSession)
        mock.launchCatalog.remember(LaunchTarget(host: "studio"), persist: false)
        check(prefs.dictionaryRepresentation().keys.sorted() == before && mock.savedDraft() == nil, "Mock mode writes no durable draft")
        store.shutdown()
        print("Session draft harness: \(checks) checks passed")
    }
}
