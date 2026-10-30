import Foundation

/// Exercises production draft creation with a CLI fake, without windows or runtimes.
@MainActor private final class DraftRunner: CLIRunner {
    nonisolated let path: String? = nil
    var calls: [[String]] = []
    var failStart = false
    var failSend = false
    var starts = 0
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(CLIArgs.full(args, host: host))
        switch args.first {
        case "config":
            return .success(.object(["config": .object(["defaults": .object(["orchestrator_runtime": .string("claude"), "agent_runtime": .string("codex")]), "hosts": .object(["build-box": .object(["repos": .object(["project": .string("/workspace/project")])])])])]))
        case "start":
            if failStart { return .local("no_capacity", "No capacity", hint: "Choose another host") }
            starts += 1
            func value(_ flag: String) -> String { args.firstIndex(of: flag).map { args[$0 + 1] } ?? "" }
            return .success(.object(["unit": .object(["host": .string(value("--host")), "name": .string("fresh-\(starts)"), "role": .string(value("--role")), "runtime": .string(value("--runtime")), "dir": .string(value("--cwd")), "activity": .string("starting")])]))
        case "send": return failSend ? .local("unreachable", "Host unavailable") : .success(.object(["result": .string("sent")]))
        case "wait": return .local("timeout", "Still starting") // Timeout must still send through the queue gate.
        default: return .success()
        }
    }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached jobs") }
}

@main struct SessionDraftHarness {
    @MainActor static func main() async throws {
        var checks = 0
        func check(_ value: @autoclosure () -> Bool, _ label: String) { precondition(value(), label); checks += 1 }
        let suite = "session-draft-harness-" + UUID().uuidString
        let prefs = UserDefaults(suiteName: suite)!
        defer { prefs.removePersistentDomain(forName: suite) }
        let runner = DraftRunner()
        let store = AirshipStore(env: [:], runner: runner, preferences: prefs)
        store.frames["build-box"] = HostStatus(id: "build-box", units: [Unit(name: "worker", role: "lane", activity: "working", dir: "/workspace/.airship/worktrees/project/worker")])
        prefs.set("build-box", forKey: "newHost.orchestrator")
        ShellState.shared.selection = .unit(host: "build-box", name: "worker")
        check(store.defaultDraftHost("agent") == "local", "Sidebar does not choose the host")
        store.beginNew()
        let draft = store.pendingSession!
        draft.text = "Review the project"
        store.beginNew()
        check(store.pendingSession === draft && draft.text == "Review the project", "Repeated New keeps one draft and its text")
        await draft.resolution?.value
        check(draft.state.host == "build-box" && draft.state.cwd == "/workspace/project", "Remembered kind host and safe repo default")
        check(!runner.calls.contains { ["start", "stop", "send", "wait"].contains($0.first ?? "") }, "New only reads")
        check(ShellActions.enabled(.sessionNext, store) && ShellActions.enabled(.chatSend, store) && ShellActions.enabled(.chatMode, store), "Draft shortcuts need no terminal")
        let commands = Palette.commands(store)
        check(commands.contains { $0.id == "draft-host:build-box" } && commands.contains { $0.id == "draft-runtime:codex" }, "Palette exposes draft values")
        var next = draft.state; next.runtime = "codex"
        store.editDraft(draft, next); await draft.resolution?.value
        next = draft.state; next.cwd = "/workspace/other"; next.model = ModelSelection(model: "example-model", effort: "high")
        store.editDraft(draft, next); await draft.resolution?.value
        store.saveNewDraft(draft)
        check(prefs.data(forKey: "newDraft.v1") != nil, "Draft choices and text persist")
        store.closeTerminal(); store.beginNew()
        let restored = store.pendingSession!
        await restored.resolution?.value
        check(restored.text == draft.text && restored.state.cwd == "/workspace/other", "Close and New restore text/folder")
        check(restored.state.model.model == "example-model", "Explicit model survives resolution")
        runner.failStart = true
        await store.launchDraft(restored)
        check(restored.target == nil && restored.editable && restored.text == "Review the project" && restored.failure != nil, "Start failure retains editable text")
        check(prefs.data(forKey: "newDraft.v1") != nil, "Failed start resaves draft")
        runner.failStart = false
        await store.launchDraft(restored)
        let target = restored.target!
        let mutations = runner.calls.filter { ["start", "wait", "send"].contains($0.first ?? "") }
        check(mutations.map { $0.first! } == ["start", "start", "wait", "send"], "First send orders start, wait, send, including wait timeout")
        check(mutations[1].contains("example-model") && mutations[1].contains("/workspace/other") && mutations[1].contains("codex"), "Start receives exact chip settings")
        check(restored.submitted && store.terminalModes[target.id] == false && store.pendingSession == nil, "First send opens submitted Chat")
        check(store.chat.draft.isEmpty && prefs.data(forKey: "newDraft.v1") == nil, "Successful send clears draft")
        check(store.chat.awaitingFirst(target, store: store), "Await first transcript despite submitted state")
        restored.awaitingSince = Date(timeIntervalSinceNow: -121)
        check(!store.chat.awaitingFirst(target, store: store), "First transcript grace is bounded")
        store.closeTerminal(); store.beginNew("agent", host: "build-box", folder: "/workspace/project")
        let terminalDraft = store.pendingSession!
        terminalDraft.text = "Keep this in Chat"
        await terminalDraft.resolution?.value
        let before = runner.calls.count
        await store.launchDraft(terminalDraft, terminal: true)
        check(!runner.calls.dropFirst(before).contains { ["send", "wait"].contains($0.first ?? "") }, "Start in Terminal sends nothing")
        check(store.terminalModes[terminalDraft.target!.id] == true && store.chat.draft == "Keep this in Chat", "Terminal retains Chat text")
        let toggledTarget = terminalDraft.target!
        let toggleBefore = runner.calls.count
        ShellActions.perform(.chatMode, store)
        check(store.terminalModes[toggledTarget.id] == false && store.chat.draft == "Keep this in Chat", "Terminal-first session returns to its preserved composer")
        check(!terminalDraft.submitted && terminalDraft.editable, "Toggling does not lock fresh session placement")
        ShellActions.perform(.chatMode, store)
        store.openTerminal("build-box", "worker")
        store.chat.draft = "Separate session text"
        check(store.terminalModes[store.terminal!.id] != true, "Another unit defaults to Chat")
        store.openTerminal(toggledTarget.host, toggledTarget.target)
        check(store.terminalModes[toggledTarget.id] == true && store.chat.draft == "Keep this in Chat", "Returning restores per-unit mode and draft")
        check(!runner.calls.dropFirst(toggleBefore).contains { ["start", "stop", "send"].contains($0.first ?? "") }, "Switching sessions or modes never submits or replaces")
        var startup = Unit(name: terminalDraft.target!.target, role: "agent", activity: "working", last_message: "Runtime startup status")
        store.apply(.host(id: "build-box", status: HostStatus(id: "build-box", units: [startup]), ts: nil))
        check(!terminalDraft.submitted, "Startup activity and a screen tail never mark submission")
        startup.dir = "/workspace/owned"; startup.owns_worktree = true
        store.frames["build-box"]?.units = [startup]
        check(!store.folderAllowed("/workspace/owned/", host: "build-box"), "Owned worktree matching normalizes trailing slash")
        check(!store.folderAllowed("/workspace/.airship/worktrees/project/worker", host: "build-box"), "Worktree heuristic excludes unknown live units")
        check(!RecentFolders.list(host: "build-box", defaults: prefs).contains("/workspace/owned"), "Unsafe folder never enters recents")
        store.closeTerminal(); store.beginNew("lane", host: "build-box", folder: "/workspace/project")
        let laneDraft = store.pendingSession!
        laneDraft.text = "Check the build"
        await laneDraft.resolution?.value
        let laneBefore = runner.calls.count
        await store.launchDraft(laneDraft)
        let laneCalls = runner.calls.dropFirst(laneBefore)
        check(laneCalls.filter { ["start", "wait", "send"].contains($0.first ?? "") }.map { $0.first! } == ["start", "wait", "send"], "Lane first Send uses the same draft pipeline")
        check(laneCalls.first?.contains("lane") == true && laneCalls.first?.contains("--idle") == true, "Plain lane starts with the chosen kind")
        store.closeTerminal(); store.beginNew("agent", host: "build-box", folder: "/workspace/project")
        let failedSend = store.pendingSession!
        failedSend.text = "Keep the failed message"
        await failedSend.resolution?.value
        runner.failSend = true
        await store.launchDraft(failedSend)
        check(failedSend.target != nil && failedSend.submitted && store.chat.draft == "Keep the failed message", "Failed first send keeps text on the new unit")
        check(store.chat.sendFailure != nil && failedSend.pendingText.isEmpty, "Send failure has recovery without an optimistic duplicate")
        failedSend.awaitingSince = Date(timeIntervalSinceNow: -121)
        store.apply(.host(id: "build-box", status: HostStatus(id: "build-box", units: [Unit(name: failedSend.target!.target, role: "agent", activity: "idle")]), ts: nil))
        check(failedSend.awaitingSince == nil, "Status feed expires first-transcript grace")
        runner.failSend = false
        store.closeTerminal(); store.beginNew("lane", host: "build-box", folder: "/workspace/project")
        let retryLane = store.pendingSession!
        retryLane.text = "Retry the lane message"
        await retryLane.resolution?.value
        runner.failStart = true; await store.launchDraft(retryLane)
        check(retryLane.editable && retryLane.text == "Retry the lane message", "Lane start failure retains the composer")
        runner.failStart = false; store.retrySession(retryLane)
        for _ in 0..<1000 { if retryLane.submitted && !store.launchQueued { break }; await Task.yield() }
        check(retryLane.submitted && retryLane.target != nil && !retryLane.frameworkDispatch, "Lane Retry preserves the plain-session send path")
        let mockRunner = DraftRunner()
        let mock = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: mockRunner, preferences: prefs)
        mock.beginNew(); let mockDraft = mock.pendingSession!; mockDraft.text = "Preview"
        await mockDraft.resolution?.value
        await mock.launchDraft(mockDraft); await mock.launchDraft(mockDraft, terminal: true)
        check(!mockRunner.calls.contains { ["start", "stop", "send", "wait"].contains($0.first ?? "") }, "Mocks never mutate CLI")
        store.shutdown(); mock.shutdown()
        print("Session draft harness: \(checks) checks passed")
    }
}
