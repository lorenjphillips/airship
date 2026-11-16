import Foundation

@MainActor private final class DraftRunner: CLIRunner {
    nonisolated let path: String? = nil
    var calls: [[String]] = []
    var startFailure: Envelope?
    var rejectRequestID = false
    var legacy = false
    var starts: [String: Int] = [:]
    var heldOptions: CheckedContinuation<Envelope, Never>?
    var holdOptions = false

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
                .object(["host": .string("build-box"), "reachable": .bool(true), "accepts": .array([.string("agent"), .string("lane")]), "agents": .array([Self.agent("claude", "default")]),
                         "last": .object(["cwd": .string("/srv/service"), "runtime": .string("claude"), "account": .string("claude:default")])]),
            ])]), command: "launch-options")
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
        case "start":
            if rejectRequestID, args.contains("--request-id") {
                var failure = Envelope.local("usage", "unexpected argument --request-id")
                failure.error?.kind = "usage"
                return failure
            }
            if let startFailure { return startFailure }
            let request = value("--request-id")
            starts[request, default: 0] += 1
            return .success(.object(["unit": .object(["host": .string(value("--host")), "name": .string("fresh-" + String(starts.count)), "role": .string(value("--role")), "runtime": .string(value("--runtime")),
                                                      "dir": .string(value("--cwd")), "activity": .string("starting"), "unit_id": .string("unit-" + request)])]))
        case "lane":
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

    @MainActor static func main() async throws {
        var checks = 0
        func check(_ value: @autoclosure () -> Bool, _ label: String) { precondition(value(), label); checks += 1 }
        func option(_ call: [String]?, _ flag: String) -> String? { call.flatMap { call in call.firstIndex(of: flag).map { call[$0 + 1] } } }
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
        let restored = store.pendingSession!
        check(restored !== draft && restored.text == "Review the project" && restored.target == draft.target, "Close and New restore the unsent draft whole")
        check(restored.requestID != draft.requestID, "A new draft has its own request id")
        store.beginNew(host: "studio", folder: "/workspace/other")
        check(store.pendingSession === restored && restored.target.host == "studio" && restored.target.cwd == "/workspace/other" && restored.text == "Review the project", "New in a folder retargets the open draft and keeps its text")
        check(!store.folderAllowed("/workspace/.airship/worktrees/project/worker", host: "build-box") && store.folderAllowed("/workspace/project", host: "studio"), "Managed worktrees are never offered as project folders")
        check(store.launchRole("studio") == "orchestrator" && store.launchRole("build-box") == "agent", "The role follows what the machine accepts")
        store.editDraft(restored) { $0.runtime = "codex" }
        check(restored.target.account == "codex:work" && restored.target.model == "alpha-large", "Changing agent picks the last used account and keeps a shared model")

        runner.startFailure = .local("no_capacity", "No capacity", hint: "Choose another machine")
        await store.launchDraft(restored)
        check(restored.failure?.code == "no_capacity" && restored.opened == nil && restored.text == "Review the project" && store.pendingSession === restored && !restored.busy, "A failed start keeps the draft, text and selection")
        let failed = runner.calls.last { $0.first == "start" }
        runner.startFailure = .local("timeout", "The CLI timed out")
        await store.launchDraft(restored)
        check(restored.failure?.code == "timeout" && restored.opened == nil, "A slow start stays retryable")
        runner.startFailure = nil
        await store.launchDraft(restored)
        let accepted = runner.calls.last { $0.first == "start" }
        check(option(failed, "--request-id") == restored.requestID && option(accepted, "--request-id") == restored.requestID, "Every retry repeats the draft's request id")
        check(option(accepted, "--prompt") == "Review the project" && option(accepted, "--account") == "work" && option(accepted, "--role") == "orchestrator" && accepted?.contains("--idle") == false, "Start carries the prompt, account and role in one command")
        check(!runner.calls.contains { ["send", "wait", "operation", "config"].contains($0.first ?? "") }, "Launch is a single start with no follow-up commands")
        let target = restored.opened!
        check(store.terminal == target && store.pendingSession == nil && store.unitForDisplay(target)?.unit_id == "unit-" + restored.requestID && store.terminalModes[target.id] == nil, "The returned thread opens at once in the default thread mode")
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
        lane.lane = LaneChoice(role: "review", ref: " 42 ")
        await store.startLane(lane)
        let laneCall = runner.calls.last { $0.first == "lane" }
        check(laneCall.map { Array($0.prefix(3)) } == ["lane", "review", "42"] && lane.opened?.target == "lane-1", "Start as lane dispatches the framework role with a trimmed reference")

        let unit = Unit(name: "fresh-1", role: "orchestrator", runtime: "codex", activity: "idle", dir: "/workspace/other")
        store.frames["studio"]?.units = [unit]
        ShellState.shared.selection = .unit(host: "studio", name: "fresh-1")
        store.closeTerminal(); store.beginNew()
        check(store.pendingSession?.target.host == "studio" && store.pendingSession?.target.cwd == "/workspace/other", "New from a selected thread inherits its machine and folder")
        store.closeTerminal(); ShellState.shared.selection = nil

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
