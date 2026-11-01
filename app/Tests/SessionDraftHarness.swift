import Foundation

/// Exercises production draft creation with a CLI fake, without windows or runtimes.
@MainActor private final class DraftRunner: CLIRunner {
    nonisolated let path: String? = nil
    var calls: [[String]] = []
    var failStart = false
    var failSend = false
    var failConfig = false
    var uncertainStart = false
    var acceptedStartFailure = false
    var operation = JSONValue.object([:])
    var starts = 0
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(CLIArgs.full(args, host: host))
        switch args.first {
        case "config":
            if failConfig { return .local("unreachable", "Configuration unavailable", hint: "Reconnect and retry") }
            return .success(.object(["config": .object(["defaults": .object(["orchestrator_runtime": .string("claude"), "agent_runtime": .string("codex")]), "hosts": .object(["build-box": .object(["repos": .object(["project": .string("/workspace/project")])])])])]))
        case "start":
            if acceptedStartFailure {
                var result = Envelope.local("internal", "Start response interrupted")
                result.error?.details = .object(["operation_id": .string("original-start")])
                return result
            }
            if uncertainStart { return .local("operation_outcome_unknown", "Inspect the original start", hint: "Refresh and inspect the operation before creating another session") }
            if failStart { return .local("no_capacity", "No capacity", hint: "Choose another host") }
            starts += 1
            func value(_ flag: String) -> String { args.firstIndex(of: flag).map { args[$0 + 1] } ?? "" }
            return .success(.object(["unit": .object(["host": .string(value("--host")), "name": .string("fresh-\(starts)"), "role": .string(value("--role")), "runtime": .string(value("--runtime")), "dir": .string(value("--cwd")), "activity": .string("starting")])]))
        case "send": return failSend ? .local("unreachable", "Host unavailable") : .success(.object(["result": .string("sent")]))
        case "operation": return .success(.object(["operation": operation]))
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
        let savedDraft = prefs.data(forKey: "newDraft.v1")!
        let otherStore = AirshipStore(env: [:], runner: runner, preferences: prefs)
        otherStore.beginNew("agent")
        await otherStore.pendingSession?.resolution?.value
        check(otherStore.pendingSession?.state.host == "local" && otherStore.pendingSession?.state.cwd == "~", "Restoring another kind never carries the prior machine folder")
        check(otherStore.pendingSession?.text == restored.text && otherStore.pendingSession?.folderChoices["build-box"] == "/workspace/other", "Restoring another kind preserves text and prior host choice")
        otherStore.shutdown()
        prefs.set(savedDraft, forKey: "newDraft.v1")
        var remoteChoice = restored.state; remoteChoice.host = "box-a"
        store.editDraft(restored, remoteChoice); await restored.resolution?.value
        check(restored.state.cwd == "~" && restored.text == "Review the project", "Host change selects destination home without carrying source path or changing text")
        remoteChoice = restored.state; remoteChoice.cwd = "/fixture/accounts/destination-user/work"
        store.editDraft(restored, remoteChoice); await restored.resolution?.value
        remoteChoice = restored.state; remoteChoice.host = "build-box"
        store.editDraft(restored, remoteChoice); await restored.resolution?.value
        check(restored.state.cwd == "/workspace/other", "Returning to a host restores its chosen folder")
        remoteChoice = restored.state; remoteChoice.host = "box-a"
        store.editDraft(restored, remoteChoice); await restored.resolution?.value
        check(restored.state.cwd == "/fixture/accounts/destination-user/work", "Remote host preserves its own checkout location")
        remoteChoice = restored.state; remoteChoice.host = "build-box"; remoteChoice.runtime = "codex"
        store.editDraft(restored, remoteChoice); await restored.resolution?.value
        remoteChoice = restored.state; remoteChoice.runtime = "codex"
        store.editDraft(restored, remoteChoice); await restored.resolution?.value
        remoteChoice = restored.state; remoteChoice.model = ModelSelection(model: "example-model", effort: "high")
        store.editDraft(restored, remoteChoice); await restored.resolution?.value
        let emptyArgs = CreateState(host: "box-a", cwd: "").argv()
        check(emptyArgs.firstIndex(of: "--cwd").map { emptyArgs[$0 + 1] } == "~", "Empty folder is an explicit destination home request")
        runner.failConfig = true
        store.editDraft(restored, restored.state); await restored.resolution?.value
        let readsOnly = runner.calls.count
        await store.resolveDraft(restored, generation: restored.resolveGeneration - 1)
        check(restored.resolutionFailed && restored.failure != nil && runner.calls.count == readsOnly, "Obsolete resolver cannot clear the current failure or issue reads")
        await store.launchDraft(restored)
        check(runner.calls.count == readsOnly && restored.text == "Review the project" && restored.failure != nil, "Failed resolution cannot start or discard text")
        await store.startSession(restored)
        check(runner.calls.count == readsOnly && restored.resolutionFailed, "Direct start cannot bypass a failed resolver")
        runner.failConfig = false
        store.editDraft(restored, restored.state); await restored.resolution?.value
        runner.failStart = true
        await store.launchDraft(restored)
        check(restored.target == nil && restored.editable && restored.text == "Review the project" && restored.failure != nil, "Start failure retains editable text")
        check(prefs.data(forKey: "newDraft.v1") != nil, "Failed start resaves draft")
        runner.failStart = false
        await store.launchDraft(restored)
        let target = restored.target!
        let mutations = runner.calls.filter { ["start", "wait", "send"].contains($0.first ?? "") }
        check(mutations.map { $0.first! } == ["start", "start", "send"], "First send requests durable acceptance immediately after start")
        check(mutations[1].contains("example-model") && mutations[1].contains("/workspace/other") && mutations[1].contains("codex"), "Start receives exact chip settings")
        check(restored.submitted && store.terminalModes[target.id] == false && store.pendingSession == nil, "First send opens submitted Chat")
        check(store.chat.draft.isEmpty && prefs.data(forKey: "newDraft.v1") == nil, "Successful send clears draft")
        check(store.chat.inputs.last?.phase == .delivered, "Native send result establishes delivery without inventing transcript events")
        check(store.chat.inputs.last?.phase == .delivered, "Time passage cannot discard delivery evidence")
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
        check(laneCalls.filter { ["start", "wait", "send"].contains($0.first ?? "") }.map { $0.first! } == ["start", "send"], "Lane first Send uses the same draft pipeline")
        check(laneCalls.first?.contains("lane") == true && laneCalls.first?.contains("--idle") == true, "Plain lane starts with the chosen kind")
        store.closeTerminal(); store.beginNew("agent", host: "build-box", folder: "/workspace/project")
        let failedSend = store.pendingSession!
        failedSend.text = "Keep the failed message"
        await failedSend.resolution?.value
        runner.failSend = true
        await store.launchDraft(failedSend)
        check(failedSend.target != nil && failedSend.submitted && store.chat.draft == "Keep the failed message", "Failed first send keeps text on the new unit")
        check(store.chat.sendFailure != nil && failedSend.pendingText.isEmpty, "Send failure has recovery without an optimistic duplicate")
        store.apply(.host(id: "build-box", status: HostStatus(id: "build-box", units: [Unit(name: failedSend.target!.target, role: "agent", activity: "idle")]), ts: nil))
        check(store.chat.inputs.last?.phase == .notAttempted && store.chat.draft == "Keep the failed message", "Status feed cannot erase failed message recovery")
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
        let placementText = "  Native draft\nwith exact spacing.  "
        let placementRow = try JSONDecoder().decode(QueuedMessage.self, from: Data(#"{"id":"placed-message","operation":"placed-operation","text":"  Native draft\nwith exact spacing.  ","status":"delivered","draft":true,"session_id":"placed-session","conversation_revision":3}"#.utf8))
        for completed in [false, true] {
            var input = ConversationInput(text: placementText, command: ["send", "original", "--text", placementText, "--draft"], messageID: "placed-message", operationID: "placed-operation", unitID: "original", conversationRevision: 3, phase: .unknown)
            if completed { input.complete(.success(.object(["result": .string("drafted")]))) }
            input.observe(placementRow, revision: 1, authoritative: true)
            check(input.phase == .drafted && !input.fenced && input.nativeEventID == nil && input.transcriptEvent == nil && input.text == placementText, "Confirmed placement and lost-response recovery stay drafted without a native user receipt")
            input.complete(.success(.object(["result": .string("queued")])))
            input.observe(QueuedMessage(id: "placed-message", status: "pending"), revision: 2)
            check(input.phase == .drafted && input.label == "Placed in Terminal · press Return there", "Late completion and queue frames cannot regress settled placement")
            let restored = try JSONDecoder().decode(ConversationInput.self, from: JSONEncoder().encode(input))
            check(restored.placesDraft && restored.phase == .drafted && restored.text == placementText, "Placement mode and exact text survive persistence")
        }
        var discoveredPlacement = ConversationInput(text: placementText, command: [], messageID: "placed-message", phase: .unknown)
        discoveredPlacement.observe(placementRow, revision: 1, authoritative: true)
        check(discoveredPlacement.phase == .drafted && discoveredPlacement.draftPlacement == true, "Exact native queue draft discriminator recovers placement without local mode metadata")
        var legacyPlacement = ConversationInput(text: placementText, command: ["send", "original", "--draft"], messageID: "legacy-placement", phase: .unknown)
        legacyPlacement.observe(QueuedMessage(id: "legacy-placement", status: "delivered"), revision: 1)
        check(legacyPlacement.phase == .drafted, "Captured draft mode remains compatible with an older queue without the optional discriminator")
        var sentInput = ConversationInput(text: placementText, command: ["send", "original", "--queue"], messageID: "sent-message", phase: .unknown)
        sentInput.observe(QueuedMessage(id: "sent-message", status: "delivered", session_id: "sent-session", native_event_id: "sent-event"), revision: 1)
        check(sentInput.phase == .delivered && sentInput.nativeEventID == "sent-event", "Ordinary sent input keeps its authentic delivered receipt")
        var invalidPlacementReceipt = placementRow; invalidPlacementReceipt.native_event_id = "unrelated-user"
        discoveredPlacement.observe(invalidPlacementReceipt, revision: 2)
        let placementQueue = MessageQueue(revision: 2, messages: [invalidPlacementReceipt])
        check(discoveredPlacement.nativeEventID == nil && placementQueue.acknowledgedIDs(known: [], nativeEventIDs: ["unrelated-user"], session: "placed-session").isEmpty, "Placement never acknowledges a native user event")
        check(placementRow.deliveryLabel == "Placed in Terminal · press Return there", "Queue projection labels placement without claiming native submission")
        for valueFlag in ["--text", "--attach", "--attach-range", "--attachment", "--launch-id", "--conversation-revision"] {
            var literalInput = ConversationInput(text: "--draft", command: ["send", "original", valueFlag, "--draft", "--queue"], messageID: "literal-message", phase: .unknown)
            literalInput.complete(.success(.object(["result": .string("sent")])))
            literalInput.observe(QueuedMessage(id: "literal-message", text: "--draft", status: "delivered", session_id: "literal-session", native_event_id: "literal-event"), revision: 1)
            check(literalInput.nativeEventID == "literal-event" && !literalInput.placesDraft && literalInput.phase == .delivered && literalInput.text == "--draft", "Literal flag-shaped argument values cannot become native placement mode")
        }
        let mockRunner = DraftRunner()
        store.closeTerminal(); store.beginNew("agent", host: "box-a", folder: "~")
        let uncertain = store.pendingSession!; uncertain.text = "Preserve uncertain launch"
        await uncertain.resolution?.value
        runner.uncertainStart = true
        await store.launchDraft(uncertain)
        let uncertainCalls = runner.calls.count
        store.retrySession(uncertain)
        await store.launchDraft(uncertain)
        check(uncertain.startUncertain && runner.calls.count == uncertainCalls && uncertain.text == "Preserve uncertain launch", "Unknown start outcome fences duplicate starts")
        store.closeTerminal(); store.beginNew("orchestrator")
        check(store.pendingSession?.startUncertain == true && store.pendingSession?.text == "Preserve uncertain launch", "Unknown outcome fence and text survive restored draft")
        check(store.pendingSession?.state.host == "box-a" && store.pendingSession?.state.kind == "agent", "Unknown start keeps its original destination and kind during restore")
        let acceptedSuite = "accepted-start-" + UUID().uuidString
        let acceptedPrefs = UserDefaults(suiteName: acceptedSuite)!
        defer { acceptedPrefs.removePersistentDomain(forName: acceptedSuite) }
        let acceptedRunner = DraftRunner(); acceptedRunner.acceptedStartFailure = true
        let acceptedStore = AirshipStore(env: [:], runner: acceptedRunner, preferences: acceptedPrefs)
        acceptedStore.beginNew("agent", host: "box-a", folder: "/workspace/original")
        let acceptedDraft = acceptedStore.pendingSession!; acceptedDraft.text = "Original start text"
        await acceptedDraft.resolution?.value; await acceptedStore.launchDraft(acceptedDraft)
        check(acceptedDraft.startUncertain && acceptedDraft.failure?.error?.details?["operation_id"]?.string == "original-start", "Any accepted start error retains its original operation fence")
        acceptedStore.shutdown()
        let reopened = AirshipStore(env: [:], runner: acceptedRunner, preferences: acceptedPrefs)
        reopened.beginNew("lane", host: "build-box", folder: "/workspace/replacement")
        check(reopened.pendingSession?.startUncertain == true && reopened.pendingSession?.state.host == "box-a" && reopened.pendingSession?.state.cwd == "/workspace/original" && reopened.pendingSession?.text == "Original start text", "Explicit New destination cannot overwrite a restored uncertain start")
        await reopened.launchDraft(reopened.pendingSession!)
        check(acceptedRunner.calls.filter { $0.first == "start" }.count == 1, "Relaunched uncertain start never issues a second start")
        let recoverable = reopened.pendingSession!
        acceptedRunner.operation = .object(["id": .string("different-start"), "command": .string("start"), "phase": .string("failed"), "outcome": .string("not_attempted")])
        await reopened.inspectStart(recoverable)
        check(recoverable.startUncertain, "A different operation cannot release original start uncertainty")
        acceptedRunner.operation = .object(["id": .string("original-start"), "command": .string("start"), "phase": .string("failed"), "outcome": .string("unknown")])
        await reopened.inspectStart(recoverable)
        check(recoverable.startUncertain, "Failure without no-attempt proof remains fenced")
        for phase in ["failed", "cancelled"] {
            recoverable.startUncertain = true; recoverable.failure = acceptedDraft.failure
            acceptedRunner.operation = .object(["id": .string("original-start"), "command": .string("start"), "phase": .string(phase), "outcome": .string("not_attempted")])
            await reopened.inspectStart(recoverable)
            check(!recoverable.startUncertain && recoverable.editable && recoverable.text == "Original start text" && acceptedRunner.calls.filter { $0.first == "start" }.count == 1, "Exact terminal no-attempt proof enables editing without starting automatically")
        }
        reopened.shutdown()
        let recoveredStore = AirshipStore(env: [:], runner: acceptedRunner, preferences: acceptedPrefs)
        recoveredStore.beginNew("agent")
        check(recoveredStore.pendingSession?.startUncertain == false && recoveredStore.pendingSession?.text == "Original start text", "Confirmed no-attempt recovery persists across relaunch")
        recoveredStore.shutdown()
        let mock = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: mockRunner, preferences: prefs)
        mock.beginNew(); let mockDraft = mock.pendingSession!; mockDraft.text = "Preview"
        await mockDraft.resolution?.value
        await mock.launchDraft(mockDraft); await mock.launchDraft(mockDraft, terminal: true)
        check(!mockRunner.calls.contains { ["start", "stop", "send", "wait"].contains($0.first ?? "") }, "Mocks never mutate CLI")
        store.shutdown(); mock.shutdown()
        print("Session draft harness: \(checks) checks passed")
    }
}
