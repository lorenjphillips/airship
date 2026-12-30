import Foundation

@MainActor private final class ReliabilityRunner: CLIRunner {
    nonisolated let path: String? = "/synthetic/airship"
    var calls: [[String]] = []
    var ready = false
    var serviceDown = false
    var failure: Envelope?
    var suspendedSend: CheckedContinuation<Envelope, Never>?
    var suspendSend = false
    var sendReply: Envelope?
    var transcriptReply: Envelope?
    var failModels = false
    var suspendInventory = false
    var inventoryReads: [CheckedContinuation<Envelope, Never>] = []
    var onRead: (([String]) -> Void)?
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(args)
        onRead?(args)
        switch args.prefix(2).joined(separator: " ") {
        case "version": return .success(.object(["version": .string("1.0.0"), "schema": .string(Schema.id)]))
        case "service status": return .success(.object(["running": .bool(ready), "ready": .bool(ready), "host": .string("box-a")]))
        case "service ensure":
            if let failure { return failure }
            ready = true; serviceDown = false
            return .success(.object(["running": .bool(true), "ready": .bool(true), "host": .string("box-a")]))
        case "host ls":
            if serviceDown { return .local("service_unavailable", "host service transport failed (disconnected)") }
            if suspendInventory { return await withCheckedContinuation { inventoryReads.append($0) } }
            return .success(.object(["hosts": .array([.object(["id": .string("box-a"), "local": .bool(true)])])]))
        default:
            if args.first == "transcript", let transcriptReply { return transcriptReply }
            if args.first == "models", failModels { return .local("unreachable", "Models unavailable") }
            if args.first == "send", suspendSend {
                return await withCheckedContinuation { suspendedSend = $0 }
            }
            if args.first == "send", let sendReply { return sendReply }
            return .success()
        }
    }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached process") }
}

@main struct ReliabilityHarness {
    @MainActor static func historicalSelection() async {
        var checks = 0
        func check(_ value: @autoclosure () -> Bool, _ label: String) { precondition(value(), label); checks += 1 }
        let shell = ShellState.shared
        let selected = shell.panel.id, page = shell.page, autofocus = shell.terminalAutofocus
        defer { shell.panel.id = selected; shell.page = page; shell.terminalAutofocus = autofocus }
        for (live, anchor) in [(false, "anchor"), (true, "anchor"), (false, ""), (true, "")] {
            let runner = ReliabilityRunner()
            runner.transcriptReply = .success(.object(["events": .array([])]))
            let store = AirshipStore(env: [:], runner: runner)
            defer { store.shutdown() }
            if live { store.frames["box-a"] = HostStatus(id: "box-a", units: [Unit(title_edit_supported: true, name: "worker", activity: "working")]) }
            let hit = HistoryHit(host: "box-a", unit: "worker", session_id: "earlier-session", event_id: anchor, snippet: "retry")
            store.chat.find.query = "retry"
            store.openHistoryHit(hit)
            let target = store.terminal!
            store.chat.draft = "  Keep the live draft.\n"
            for _ in 0..<3 { shell.activate(shell.shownKey(store), store, focusTerminal: false) }
            check(store.terminal == target && store.historyHit == hit, "Native History selection echoes retain the mounted anchor")
            check(store.editableWindowTitle == nil, "A History match never edits the live thread title")
            check(store.chat.find.open && store.chat.find.query == "retry", "History selection echoes retain Find")
            await store.chat.showHit(hit, target: target, store: store)
            shell.activate(shell.shownKey(store), store, focusTerminal: false)
            check(store.chat.contextSession == hit.session_id && store.chat.contextAnchor == hit.event_id, "Loaded history retains its session and event")
            check(!ShellActions.enabled(.interruptTurn, store) && !ShellActions.enabled(.chatSend, store), "Historical shortcuts cannot mutate the live unit")
            ShellActions.perform(.interruptTurn, store); ShellActions.perform(.chatSend, store)
            check(store.chat.find.open && store.chat.draft == "  Keep the live draft.\n", "Disabled history shortcuts retain Find and exact draft")
            check(!store.showsTerminal(target), "History stays in Chat")
            let expected = ["transcript", hit.unit, "--session", hit.session_id] + (anchor.isEmpty ? [] : ["--around", anchor]) + ["--tail", "40"]
            check(runner.calls == [expected], "Historical context only reads the captured session and optional anchor")
            shell.activate(RowID.page(.moves).key, store, focusTerminal: false)
            check(store.terminal == nil && store.historyHit == nil && !store.chat.find.open, "Selecting a different page closes historical context")
        }
        let store = AirshipStore(env: [:], runner: ReliabilityRunner(), feedsEnabled: false)
        defer { store.shutdown() }
        let worker = Unit(title_edit_supported: true, name: "worker", activity: "working", unit_id: "worker-id")
        store.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [worker, Unit(name: "legacy", activity: "idle")])
        store.openTerminal("box-a", "worker")
        check(store.editableWindowTitle?.1 == worker, "The window title is editable for a supported live thread")
        store.frames["box-a"]?.units?[0].activity = "stopped"
        check(store.editableWindowTitle == nil, "A stopped thread has a static title")
        store.openTerminal("box-a", "legacy")
        check(store.editableWindowTitle == nil, "A thread without title-edit support has a static title")
        shell.activate(RowID.page(.history).key, store, focusTerminal: false)
        check(store.editableWindowTitle == nil, "History has a static title")
        print("Historical selection checks passed: \(checks)")
    }

    @MainActor private final class LaneRunner: CLIRunner {
        nonisolated let path: String? = "/mock/airship"
        var calls: [[String]] = [], replies: [Envelope] = []
        func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope { calls.append(args); return replies.isEmpty ? .success() : replies.removeFirst() }
        nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { .success() }
    }

    @MainActor static func laneStops() async {
        let shell = ShellState.shared, runner = LaneRunner()
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: runner, feedsEnabled: false)
        defer { shell.expandedParents = []; store.shutdown() }
        for closing in [false, true] {
            let verb = closing ? "close" : "stop", unit = Unit(name: "planner", role: "orchestrator", unit_id: "u-planner")
            var refusal = Envelope.local("confirmation_required", "This also stops running lanes: 3")
            refusal.error?.details = .object(["running_lanes": .number(3), "unreachable_hosts": .array([.string("box-b")])])
            runner.calls = []; store.toast = nil
            runner.replies = [refusal, .success(.object(["stopped_lanes": .array([.string("a"), .string("b")]), "left_lanes": .array([.object([:])])]))]
            await UnitActions.run("box-a", unit, store, closing: closing)
            guard case .laneStop(let stop)? = store.sheet else { preconditionFailure("Running lanes must be confirmed") }
            precondition(runner.calls == [[verb, "u-planner"]] && store.toast == nil, "The warning replaces the failure toast")
            precondition(stop.warning == "This also \(verb)s 3 running lanes" && stop.message(label: { $0 }).contains("box-b did not answer"))
            store.sheet = nil
            await stop.confirm(store)
            precondition(runner.calls.last == [verb, "u-planner", "--with-lanes"] && store.toast?.message.contains("planner and 2 lanes") == true)
            precondition(store.toast?.hint?.hasPrefix("1 lane still running") == true)
        }
        runner.calls = []
        await UnitActions.run("box-a", Unit(name: "solo"), store, closing: false)
        precondition(runner.calls == [["stop", "solo"]] && store.sheet == nil, "Units without lanes stop at once")
        store.frames["box-a"] = HostStatus(id: "box-a", units: [Unit(name: "planner", role: "orchestrator", unit_id: "u-planner")])
        store.frames["box-b"] = HostStatus(id: "box-b", units: [
            Unit(name: "far", role: "lane", activity: "working", owner: "box-a:u-planner", phase: "live"),
            Unit(name: "past", role: "lane", activity: "done", owner: "box-a:u-planner", phase: "stopped")])
        precondition(SidebarTree.order(store) == ["unit:box-a:planner"])
        SidebarTree.reveal("box-b", "far", store)
        precondition(SidebarTree.order(store) == ["unit:box-a:planner", "unit:box-b:far"], "A lane on another host nests under its owner and finished lanes have no row")
    }

    @MainActor static func filtering(_ store: AirshipStore) {
        let shell = ShellState.shared, open = shell.openPanes
        defer { shell.collapsedHosts = []; shell.openPanes = open; shell.filterText = "" }
        let groups: [SidebarGroup] = [.host("box-a"), .parent("box-a:planner"), .parent(HostedUnit.lanesKey("box-a")), .panes("box-a")]
        let selections: [RowID] = [.host("box-a"), .unit(host: "box-a", name: "planner"), .pane(host: "box-a", ref: "%1")]
        for expanded in [false, true] {
            shell.filterText = ""
            for group in groups { SidebarTree.setOpen(group, expanded, store) }
            let before = (shell.collapsedHosts, shell.expandedParents, shell.openPanes)
            shell.filterText = "build"
            let visible = SidebarTree.order(store)
            precondition(visible == ["unit:box-a:planner", "unit:box-a:build-auth"], "A filter shows matches and their ancestors whatever was collapsed")
            for group in groups {
                precondition(SidebarTree.isOpen(group, store), "A filter draws every group open")
                SidebarTree.toggle(group, store)
            }
            for selection in selections {
                shell.selection = selection
                for arrow in [false, true] { precondition(SidebarTree.disclose(arrow, store), "Arrow keys on a forced-open row are consumed") }
            }
            shell.activate(RowID.unit(host: "box-a", name: "build-auth").key, store, focusTerminal: false)
            ShellActions.perform(.nextUnit, store)
            precondition(SidebarTree.order(store) == visible)
            shell.filterText = ""
            precondition((shell.collapsedHosts, shell.expandedParents, shell.openPanes) == before, "Clearing the filter restores the expansion chosen before it")
            for group in groups {
                SidebarTree.toggle(group, store)
                precondition(SidebarTree.isOpen(group, store) != expanded, "Without a filter every group still toggles")
            }
        }
    }

    @MainActor static func navigation() {
        var checks = 0
        func check(_ value: @autoclosure () -> Bool, _ label: String) { precondition(value(), label); checks += 1 }
        let shell = ShellState.shared
        let selection = shell.panel.id, collapsed = shell.collapsedHosts, expanded = shell.expandedParents
        let filter = shell.filterText, focus = shell.terminalFocused, autofocus = shell.terminalAutofocus
        defer {
            shell.panel.id = selection; shell.collapsedHosts = collapsed; shell.expandedParents = expanded
            shell.filterText = filter; shell.terminalFocused = focus; shell.terminalAutofocus = autofocus
        }
        shell.collapsedHosts = []; shell.expandedParents = []; shell.filterText = ""
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], feedsEnabled: false)
        defer { store.shutdown() }
        store.frames["box-a"] = HostStatus(id: "box-a", units: [
            Unit(name: "planner", role: "orchestrator"), Unit(name: "build-auth", role: "lane", parent: "planner"),
            Unit(name: "review", role: "lane", parent: "planner"), Unit(name: "docs", role: "agent")])
        store.frames["box-b"] = HostStatus(id: "box-b", units: [Unit(title: "Refresh dependencies", name: "cache", role: "agent")])
        shell.filterText = "dependencies"
        let cache = RowID.unit(host: "box-b", name: "cache")
        check(SidebarTree.visibleHosts(store) == ["box-b"] && SidebarTree.order(store) == [cache.key],
              "A title-only match shows the sole thread on its machine and includes it in navigation")
        shell.filterText = ""
        let parent = RowID.unit(host: "box-a", name: "planner"), child = RowID.unit(host: "box-a", name: "build-auth")
        SidebarTree.setOpen(.parent("box-a:planner"), true, store)
        let numbers = SidebarTree.shortcutNumbers(store)
        check(numbers[parent] == 1 && numbers[child] == 2, "A visible parent and child both get shortcut hints")
        for row in [parent, child] {
            if let number = numbers[row] { ShellActions.perform(.unitN, store, n: number) }
            check(shell.shownKey(store) == row.key, "Each hinted shortcut opens its row")
        }
        SidebarTree.setOpen(.parent("box-a:planner"), false, store)
        shell.activate(RowID.unit(host: "box-a", name: "build-auth").key, store, focusTerminal: false)
        check(ShellActions.visualUnits(store).allSatisfy { $0.1.displayName != "build-auth" }, "Displayed child begins under a collapsed parent")
        for _ in 0..<4 {
            ShellActions.perform(.nextUnit, store)
            check(store.terminal?.target == "review", "Next reveals the displayed child and advances to its sibling")
            ShellActions.perform(.previousUnit, store)
            check(store.terminal?.target == "build-auth", "Rapid previous returns to the original child")
        }
        check(shell.expandedParents == ["box-a:planner"], "Only the displayed unit ancestors expand")
        shell.collapsedHosts.insert("box-a")
        ShellActions.perform(.nextUnit, store)
        check(store.terminal?.target == "review" && !shell.collapsedHosts.contains("box-a"), "Navigation reveals the displayed host before stepping")
        filtering(store)
        shell.expandedParents = []
        store.frames["box-a"] = HostStatus(id: "box-a", units: [Unit(name: "first"), Unit(name: "middle"), Unit(name: "last")])
        store.frames["box-b"] = HostStatus(id: "box-b", units: [Unit(name: "first")])
        let rows = ShellActions.visualUnits(store).map { RowID.unit(host: $0.0, name: $0.1.displayName).key }
        check(rows.count == 4, "Navigation fixture has four visible units")
        for terminalFocus in [false, true] {
            shell.terminalFocused = terminalFocus
            shell.activate(rows[1], store, focusTerminal: terminalFocus)
            for _ in 0..<4 {
                ShellActions.perform(.nextUnit, store)
                check(shell.shownKey(store) == rows[2] && shell.panel.id == rows[2], "Next advances the displayed row synchronously")
                ShellActions.perform(.previousUnit, store)
                check(shell.shownKey(store) == rows[1] && shell.panel.id == rows[1], "Rapid previous returns to the displayed row")
            }
            ShellActions.perform(.nextUnit, store)
            shell.panel.id = rows[0]
            check(shell.shownKey(store) == rows[2], "Delayed panel state does not replace visible content")
            ShellActions.perform(.previousUnit, store)
            check(shell.shownKey(store) == rows[1] && shell.panel.id == rows[1], "Previous follows the visible row while panel state lags")
            check(shell.terminalAutofocus == terminalFocus, "Stepping preserves terminal focus policy")
        }
        shell.activate(rows[0], store, focusTerminal: false)
        ShellActions.perform(.previousUnit, store)
        check(shell.shownKey(store) == rows[3], "Previous wraps across hosts")
        ShellActions.perform(.nextUnit, store)
        check(shell.shownKey(store) == rows[0], "Next wraps across hosts without confusing equal names")
        ShellActions.perform(.unitN, store, n: 2)
        check(shell.shownKey(store) == rows[1], "Numbered unit shortcuts follow visual position")
        store.closeTerminal(); shell.panel.id = nil
        ShellActions.perform(.previousUnit, store)
        check(shell.shownKey(store) == rows[3], "Previous without a displayed unit starts at the last row")
        store.closeTerminal(); shell.panel.id = nil
        ShellActions.perform(.nextUnit, store)
        check(shell.shownKey(store) == rows[0], "Next without a displayed unit starts at the first row")
        store.frames = [:]
        let previous = store.terminal
        ShellActions.perform(.nextUnit, store)
        check(store.terminal == previous, "No visible units leaves the current conversation mounted")
        print("Unit navigation checks passed: \(checks)")
    }

    @MainActor static func pushedQueue() async {
        let runner = ReliabilityRunner()
        runner.suspendSend = true
        runner.transcriptReply = .success(.object(["session_id": .string("session"), "events": .array([])]))
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: runner)
        defer { store.shutdown() }
        var unit = Unit(name: "worker", activity: "idle", session_id: "session")
        unit.unit_id = "unit"; unit.launch_id = "launch"; unit.conversation_revision = 0
        unit.queue = MessageQueue(revision: 1, messages: [])
        unit.pending = .object(["apply": .string("idle"), "model": .string("fixture-model"), "effort": .string("high")])
        store.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [unit])
        store.openTerminal("box-a", "worker")
        guard let target = store.terminal else { preconditionFailure("target") }
        store.terminalModes[target.id] = false
        await store.chat.open(target, store: store)
        store.chat.draft = "Synthetic pushed message"
        store.chat.send(target, store: store)
        for _ in 0..<1000 { if runner.suspendedSend != nil { break }; await Task.yield() }
        precondition(runner.suspendedSend != nil)
        var message = QueuedMessage(id: "message", text: "Synthetic pushed message", status: "pending", session_id: "session", operation: "operation", conversation_revision: 0)
        let stale = MessageQueue(revision: 2, messages: [message])
        unit.queue = stale
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [unit]), ts: nil))
        precondition(store.chat.queueProjection(unit).messages.count == 1 && store.unitForDisplay(target)?.hasPending == true)
        message.status = "delivered"; message.native_event_id = "native"
        unit.queue = MessageQueue(revision: 4, messages: [message]); unit.activity = "working"
        unit.model = "fixture-model"; unit.effort = "high"; unit.pending = nil
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [unit]), ts: nil))
        precondition(store.chat.queueProjection(unit).messages.isEmpty && store.unitForDisplay(target)?.activity == "working")
        store.chat.observeQueue(stale, target: target)
        store.chat.history.apply([TranscriptEvent(id: "native", kind: "user", text: message.text)])
        runner.suspendedSend?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string("message"), "operation_id": .string("operation")])))
        runner.suspendedSend = nil
        for _ in 0..<1000 { if !store.chat.sending { break }; await Task.yield() }
        precondition(store.chat.queueProjection(unit).messages.isEmpty && store.chat.inputs.first?.phase == .delivered)
        precondition(store.chat.queue(nil).revision == 4 && store.unitForDisplay(target)?.hasPending == false)
        precondition(store.chat.queueProjection(unit).inputs.isEmpty)
        var removed = ConversationInput(text: "Removed", command: ["send", "worker"])
        removed.complete(.success(.object(["result": .string("queued"), "message_id": .string("removed"), "revision": .number(5)])))
        store.chat.inputs.append(removed)
        precondition(store.chat.queueProjection(unit).inputs.contains { $0.id == removed.id })
        store.chat.observeQueue(MessageQueue(revision: 6, messages: []), target: target)
        precondition(store.chat.queueProjection(unit).inputs.isEmpty && !store.chat.inputs.contains { $0.id == removed.id })
        print("Pushed queue replaces optimistic acceptance and rejects late snapshots.")
    }

    @MainActor private static func chatStore(_ cli: MockCLI) async -> (AirshipStore, TermTarget) {
        cli.useChatResponse("transcript", .success(.object(["session_id": .string("session"), "events": .array([])])))
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: cli)
        var unit = Unit(name: "worker", runtime: "codex", activity: "working", session_id: "session")
        unit.unit_id = "unit"; unit.launch_id = "launch"; unit.conversation_revision = 0
        store.frames["studio"] = HostStatus(id: "studio", units: [unit])
        store.openTerminal("studio", "worker")
        guard let target = store.terminal else { preconditionFailure("Missing chat target") }
        store.terminalModes[target.id] = false
        await store.chat.open(target, store: store)
        await store.chat.composerCommands.load(target, identity: ComposerCommands.identity(target, store: store), store: store)
        return (store, target)
    }

    @MainActor private static func waitUntil(_ complete: () -> Bool, line: UInt = #line) async {
        let deadline = ContinuousClock.now + .seconds(5)
        while !complete() {
            precondition(ContinuousClock.now < deadline, "Timed out waiting for mock completion", line: line)
            try? await Task.sleep(for: .milliseconds(2))
        }
    }

    @MainActor static func testWaitForDelayedCompletion() async {
        var done = false
        Task {
            try? await Task.sleep(for: .milliseconds(50))
            done = true
        }
        await waitUntil { done }
        precondition(done)
    }

    @MainActor static func testQueuedTerminalHandoff() async {
        for switched in [false, true] {
            let cli = MockCLI(fixtures: nil)
            let (store, target) = await chatStore(cli)
            defer { store.shutdown() }
            let chat = store.chat
            cli.useChatResponse("send", .success(.object(["result": .string("queued"), "message_id": .string("placement")])))
            chat.draft = "/model saved"
            chat.send(target, store: store)
            await waitUntil { !chat.isSending(target) }
            precondition(chat.inputs.last?.phase == .queued && !store.showsTerminal(target))
            let pending = QueuedMessage(id: "placement", conversation_revision: 0, draft: true)
            let other = QueuedMessage(id: "other", status: "delivered", draft: true)
            chat.observeQueue(MessageQueue(revision: 1, messages: [pending, other]), target: target)
            precondition(!store.showsTerminal(target))
            if switched {
                store.openTerminal("studio", "other")
                store.openTerminal("studio", "worker")
                await chat.open(target, store: store)
            }
            var delivered = pending
            delivered.status = "delivered"
            let snapshot = MessageQueue(revision: 2, messages: [delivered])
            chat.observeQueue(snapshot, target: target)
            precondition(chat.inputs.last?.phase == .drafted)
            precondition(store.showsTerminal(target) == !switched)
            store.terminalModes[target.id] = false
            chat.observeQueue(snapshot, target: target)
            precondition(!store.showsTerminal(target))
        }
    }

    @MainActor static func testTerminalHandoffRequiresConfirmedPlacement() async {
        for succeeds in [false, true] {
            let cli = MockCLI(fixtures: nil)
            let (store, target) = await chatStore(cli)
            defer { store.shutdown() }
            let chat = store.chat
            chat.draft = "/resume  saved"
            precondition(!chat.canSubmit(target, store: store))
            chat.send(target, store: store)
            precondition(chat.draft == "/resume  saved")
            precondition(chat.inputs.isEmpty)
            precondition(!store.showsTerminal(target))
            cli.useChatResponse("send", succeeds ? .success(.object(["result": .string("drafted")])) : .local("invalid_value", "Rejected"))
            chat.draft = "/model  saved"
            chat.send(target, store: store)
            precondition(!store.showsTerminal(target))
            await waitUntil { !chat.isSending(target) }
            let send = cli.calls.filter { $0.first == "send" }
            precondition(send.count == 1)
            precondition(send.first?.contains("--draft") == true)
            precondition(send.first?.contains("/model  saved") == true)
            precondition(store.showsTerminal(target) == succeeds)
            precondition(chat.draft == (succeeds ? "" : "/model  saved"))
            precondition(chat.inputs.last?.phase == (succeeds ? .drafted : .notAttempted))
        }
    }

    @MainActor static func testInterruptFeedbackExpiresWithTranscriptProgress() async {
        for native in ["Turn interrupted.", "[Request interrupted by user]", ""] {
            let cli = MockCLI(fixtures: nil)
            let (store, target) = await chatStore(cli)
            defer { store.shutdown() }
            let chat = store.chat
            cli.useChatResponse("interrupt", .success(.object(["result": .string(native.isEmpty ? "not_working" : "interrupted")])))
            chat.history.apply([TranscriptEvent(id: "question", kind: "user", text: "Start")])
            chat.interrupt(target, store: store)
            await waitUntil { !chat.interrupting }
            precondition(chat.interruptNotice == (native.isEmpty ? "Turn already finished" : "Turn interrupted"))
            if !native.isEmpty {
                let notice = TranscriptEvent(id: "native", kind: "notice", text: native)
                chat.history.apply([notice])
                chat.observeInputs(target: target)
                precondition(chat.interruptNotice == nil)
                chat.history.apply([notice])
                precondition(chat.history.items.filter { $0.kind == "notice" }.count == 1)
            }
            chat.history.apply([TranscriptEvent(id: "done", kind: "assistant", text: "Done")])
            chat.observeInputs(target: target)
            precondition(chat.interruptNotice == nil)
            precondition(chat.history.items.last?.event.text == "Done")
        }
    }

    @MainActor static func testNativeNoticeBeforeInterruptResponseWins() async {
        let cli = MockCLI(fixtures: nil)
        let (store, target) = await chatStore(cli)
        defer { store.shutdown() }
        cli.useChatResponse("interrupt", .success(.object(["result": .string("interrupted")])))
        store.chat.interrupt(target, store: store)
        precondition(store.chat.interrupting)
        store.chat.history.apply([TranscriptEvent(id: "native", kind: "notice", text: "Turn interrupted.")])
        await waitUntil { !store.chat.interrupting }
        precondition(!store.chat.interrupting)
        precondition(store.chat.interruptNotice == nil)
    }

    @MainActor static func main() async throws {
        await testWaitForDelayedCompletion()
        await testQueuedTerminalHandoff()
        await testTerminalHandoffRequiresConfirmedPlacement()
        await testInterruptFeedbackExpiresWithTranscriptProgress()
        await testNativeNoticeBeforeInterruptResponseWins()
        print("Chat command and interruption checks passed")
        await pushedQueue()
        await historicalSelection()
        navigation()
        await laneStops()
        await reservations()
        try await controlReceipts()
        await sheetRecovery()
        await sendRecovery()
        var checks = 0
        func check(_ value: @autoclosure () -> Bool, _ label: String) { precondition(value(), label); checks += 1 }
        let suite = "reliability-" + UUID().uuidString
        let preferences = UserDefaults(suiteName: suite)!
        defer { preferences.removePersistentDomain(forName: suite) }
        let runner = ReliabilityRunner()
        let store = AirshipStore(env: [:], runner: runner, preferences: preferences)
        check(store.onboarding == nil, "Cold launch must not flash setup before inspection")
        runner.serviceDown = true
        await store.launch()
        let commands = runner.calls.map { $0.prefix(2).joined(separator: " ") }
        check(!commands.contains("service status"), "Launch reads never wait behind a service pre-check")
        check(commands.filter { $0 == "service ensure" }.count == 1 && commands.lastIndex(of: "host ls")! > commands.firstIndex(of: "service ensure")!, "An unavailable service is ensured once, then the startup reads repeat")
        check(store.inventory.first?.id == "box-a" && store.connectionFailure == nil, "Startup reads recover after the service is ensured")
        runner.calls = []
        await store.launch()
        check(!runner.calls.contains { $0.prefix(2).elementsEqual(["service", "ensure"]) }, "Healthy service is never restarted")
        runner.ready = false; runner.serviceDown = true; runner.failure = .local("caller_unverified", "Cannot verify this client")
        runner.calls = []; await store.launch()
        check(store.onboarding == nil && store.connection == .failed && runner.calls.filter { $0.first == "host" }.count == 1, "Authentication failure never masquerades as missing setup")
        runner.failure = nil; runner.ready = true; runner.serviceDown = false; await store.launch()
        runner.failModels = true
        _ = await store.roster("box-b")
        let failedReads = runner.calls.filter { $0.first == "models" }.count
        runner.failModels = false
        _ = await store.roster("box-b")
        check(runner.calls.filter { $0.first == "models" }.count == failedReads + 2, "Failed model reads must not cache an empty roster")
        store.toast = nil

        let offline = Envelope.local("service_unavailable", "Service connection was interrupted", hint: "Recheck connection")
        store.show(offline, args: ["status"], host: "box-b")
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true), ts: nil))
        check(store.toast != nil, "Unrelated machine cannot clear a connection warning")
        store.lastSeen["unseen-box"] = Date()
        check(store.isStale("unseen-box"), "Inventory presence cannot invent host readiness")
        store.apply(.beat(id: "box-b", ts: nil))
        check(store.toast != nil, "Heartbeat alone cannot clear a connection warning")
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true), ts: nil))
        check(store.toast == nil, "Authoritative same-host recovery clears safe-read warning")
        store.show(offline, args: ["models", "ls"], host: "local")
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true), ts: nil))
        check(store.toast == nil, "Local alias recovery matches the verified local host")
        store.show(offline, args: ["send", "worker", "--text", "Exact text"], host: "box-b")
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true), ts: nil))
        check(store.toast?.command?.contains("send worker") == true, "Fresh frame never hides a failed action")
        let unknown = Envelope.local("operation_outcome_unknown", "Delivery unconfirmed", hint: "airship operation ls")
        store.show(unknown, args: ["answer", "decision", "--text", "Exact answer"], host: "box-b")
        store.show(offline, args: ["status"], host: "box-a")
        check(store.toast?.message == "Delivery unconfirmed", "Read failure cannot replace uncertain action recovery")
        store.apply(.hostError(id: "box-b", error: BriefError(code: "unreachable", message: "Disconnected", hint: "Recheck"), ts: nil))
        store.apply(.beat(id: "box-b", ts: nil))
        check(store.frames["box-b"]?.reachable == false, "A beat cannot invent host recovery")

        let target = TermTarget(host: "box-b", target: "fresh", title: "Fresh")
        store.openTerminal(target.host, target.target)
        check(ShellState.shared.shownKey(store) == RowID.unit(host: target.host, name: target.target).key, "Selected unit stays a unit during an omitted feed row")
        store.frames[target.host] = HostStatus(id: target.host, reachable: true, units: [Unit(name: target.target, role: "orchestrator", activity: "idle")])
        store.chat.keepFirstDraft("First exact text", target: target, store: store)
        runner.suspendSend = true
        let send = Task { await store.chat.sendFirst(target, text: "First exact text", store: store) }
        for _ in 0..<1000 { if runner.suspendedSend != nil { break }; await Task.yield() }
        check(runner.suspendedSend != nil, "First send reached controlled reply gate")
        check(!runner.calls.contains { $0.first == "wait" }, "Durable first input acceptance cannot wait on native transcript readiness")
        store.chat.draft = "New text typed during send"
        store.openTerminal("box-a", "another")
        runner.suspendedSend?.resume(returning: unknown); runner.suspendedSend = nil
        await send.value
        store.openTerminal(target.host, target.target)
        check(store.chat.draft == "New text typed during send", "Failed first send preserves newer edits across selection")
        check(store.chat.sendFailure?.code == "operation_outcome_unknown", "Unknown first send remains explicit")
        store.apply(.host(id: target.host, status: HostStatus(id: target.host, reachable: true, units: []), ts: nil))
        check(store.canCompose(target), "An omitted selected row preserves the composer")
        check(!store.canSend(target), "An omitted selected row cannot authorize another send")
        check(store.chat.draft == "New text typed during send", "Omitted rows preserve exact draft text")
        let before = runner.calls.filter { $0.first == "send" }.count
        store.chat.send(target, store: store)
        await Task.yield()
        check(runner.calls.filter { $0.first == "send" }.count == before, "Uncertain first send cannot be resent")
        store.wake()
        store.apply(.host(id: target.host, status: HostStatus(id: target.host, reachable: true), ts: nil))
        check(runner.calls.filter { ["send", "answer", "start"].contains($0.first ?? "") }.count == before, "Wake and feed recovery never replay user input")
        store.shutdown()
        runner.suspendInventory = true
        let first = Task { await store.reloadInventory() }
        for _ in 0..<1000 { if runner.inventoryReads.count == 1 { break }; await Task.yield() }
        let second = Task { await store.reloadInventory() }
        for _ in 0..<1000 { if runner.inventoryReads.count == 2 { break }; await Task.yield() }
        check(runner.inventoryReads.count == 2, "Concurrent inventory reads reached controlled completions")
        runner.inventoryReads[1].resume(returning: .success(.object(["hosts": .array([.object(["id": .string("new-box")])])])))
        await second.value
        runner.inventoryReads[0].resume(returning: .success(.object(["hosts": .array([.object(["id": .string("old-box")])])])))
        await first.value
        check(store.inventory.first?.id == "new-box", "Older inventory cannot replace a newer read")
        runner.inventoryReads = []
        let shutdownRead = Task { await store.reloadInventory() }
        for _ in 0..<1000 { if !runner.inventoryReads.isEmpty { break }; await Task.yield() }
        check(runner.inventoryReads.count == 1, "Shutdown regression reached controlled read")
        store.shutdown()
        runner.inventoryReads[0].resume(returning: .success(.object(["hosts": .array([])])))
        await shutdownRead.value
        check(store.inventory.first?.id == "new-box", "Shutdown invalidates in-flight reads without erasing cached state")
        let gatedRunner = ReliabilityRunner()
        let gated = AirshipStore(env: [:], runner: gatedRunner, preferences: preferences)
        gated.frames["box-a"] = HostStatus(id: "box-a", reachable: true)
        gated.frames["box-b"] = HostStatus(id: "box-b", reachable: false)
        let launchDraft = ThreadDraft(LaunchTarget(host: "box-b", cwd: "/workspace/project", runtime: "claude"))
        launchDraft.text = "Retain this draft"
        gated.pendingSession = launchDraft
        await gated.launchDraft(launchDraft)
        check(gatedRunner.calls.isEmpty && launchDraft.text == "Retain this draft", "Disconnected launch issues no commands and keeps its text")
        gated.frames["box-b"]?.reachable = true
        gatedRunner.onRead = { args in if args.first == "start" { gated.frames["box-b"]?.reachable = false } }
        await gated.launchDraft(launchDraft)
        check(gatedRunner.calls.filter { $0.first == "start" }.count == 1 && launchDraft.opened == nil && launchDraft.failure != nil && launchDraft.text == "Retain this draft", "A start with no readable result keeps the draft for a safe retry")
        let firstRequest = gatedRunner.calls.first { $0.first == "start" }.flatMap { call in call.firstIndex(of: "--request-id").map { call[$0 + 1] } }
        await gated.launchDraft(launchDraft)
        check(gatedRunner.calls.filter { $0.first == "start" }.count == 1, "Retry stays fenced while the machine is unreachable")
        gated.frames["box-b"]?.reachable = true; gatedRunner.onRead = nil
        await gated.launchDraft(launchDraft)
        let retryRequest = gatedRunner.calls.last { $0.first == "start" }.flatMap { call in call.firstIndex(of: "--request-id").map { call[$0 + 1] } }
        check(firstRequest != nil && firstRequest == retryRequest, "Retry repeats the same request id")
        gated.shutdown()
        check(!gated.canMutate("box-a"), "Shutdown fences further session mutations")
        print("Reliability harness: \(checks) checks passed")
    }
    @MainActor static func controlReceipts() async throws {
        var checks = 0
        func check(_ value: Bool, _ label: String) { precondition(value, label); checks += 1 }
        let raw = #"{"id":"control","text":"/clear","status":"delivered","operation":"clear-operation","session_id":"original","conversation_revision":0,"control_receipt":{"kind":"clear","session_id":"next","conversation_revision":1,"future":true}}"#
        let delivered = try JSONDecoder().decode(QueuedMessage.self, from: Data(raw.utf8))
        for runtime in ["claude", "codex"] {
            for switched in [false, true] {
                let runner = ReliabilityRunner()
                runner.sendReply = .success(.object(["result": .string("queued"), "message_id": .string("control"), "operation_id": .string("clear-operation")]))
                runner.transcriptReply = .success(.object(["events": .array([]), "unavailable": .bool(true), "reason": .string("transcript_missing")]))
                let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: runner)
                defer { store.shutdown() }
                var unit = Unit(name: "worker", runtime: runtime, activity: "idle", session_id: "original")
                unit.unit_id = "unit"; unit.launch_id = "launch"; unit.conversation_revision = 0
                store.frames["box-a"] = HostStatus(id: "box-a", units: [unit])
                store.openTerminal("box-a", "worker")
                let target = store.terminal!
                await store.chat.open(target, store: store)
                await store.chat.composerCommands.load(target, identity: ComposerCommands.identity(target, store: store), store: store)
                store.chat.draft = "/clear"
                check(store.chat.canSubmit(target, store: store), "Clear reaches ordinary composer admission")
                store.chat.send(target, store: store)
                for _ in 0..<1000 where store.chat.isSending(target) { await Task.yield() }
                check(store.chat.inputs.first?.phase == .queued, "Clear has durable queue acceptance")
                let original = store.chat.inputs[0]
                store.chat.draft = "First ordinary input\n"
                let file = DraftAttachment(path: "/example/next.txt", name: "next.txt", size: 1, kind: "file")
                store.chat.draftAttachments = [file]
                var attempted = delivered; attempted.status = "delivery_unknown"
                store.chat.observeQueue(MessageQueue(revision: 1, messages: [attempted]), target: target)
                if switched { store.openTerminal("box-b", "other"); store.chat.draft = "Independent draft" }
                store.chat.observeQueue(MessageQueue(revision: 2, messages: [delivered]), target: target)
                if switched {
                    check(store.chat.inputs.isEmpty && store.chat.draft == "Independent draft", "Control receipt stays with original selection")
                    store.openTerminal(target.host, target.target)
                    await store.chat.open(target, store: store)
                }
                check(store.chat.queueProjection(unit).messages.isEmpty && store.chat.queueProjection(unit).inputs.isEmpty, "Control receipt settles without a native user event")
                check(store.chat.inputs[0].id == original.id && store.chat.inputs[0].session == "original" && store.chat.inputs[0].conversationRevision == 0, "Control preserves original accepted ownership")
                check(store.chat.inputs[0].transcriptEvent == nil && store.chat.history.items.isEmpty, "Control never fabricates user history")
                check(store.chat.awaitingFirstTranscript && store.chat.canSubmit(target, store: store), "Control does not consume ordinary first-input eligibility")
                check(store.chat.draft == "First ordinary input\n" && store.chat.draftAttachments == [file], "Control preserves next bytes and attachments")
                unit.session_id = "next"; unit.conversation_revision = 1; unit.queue = MessageQueue(revision: 2, messages: [delivered])
                store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [unit]), ts: nil))
                await store.chat.open(target, store: store)
                check(store.chat.awaitingFirstTranscript && store.chat.canSubmit(target, store: store) && store.chat.history.items.isEmpty, "Authenticated clear generation remains ready for first ordinary input")
                check(store.chat.queueProjection(unit).messages.isEmpty && runner.calls.filter { $0.first == "send" }.count == 1, "Clear receipt converges without replay")
            }
        }
        print("Control receipt compose: \(checks) checks passed")
    }
    @MainActor static func reservations() async {
        var checks = 0
        func check(_ value: Bool) { precondition(value, "Accepted reservation compose recovery check \(checks + 1)"); checks += 1 }
        for runtime in ["claude", "codex"] {
            let runner = ReliabilityRunner()
            runner.suspendSend = true
            let store = AirshipStore(env: [:], runner: runner)
            store.inventory = [InventoryHost(id: "box-a", local: true)]
            defer { store.shutdown() }
            var unit = Unit(name: "worker", runtime: runtime, activity: "idle")
            unit.unit_id = "unit"; unit.launch_id = "launch"; unit.conversation_revision = 0
            store.frames["box-a"] = HostStatus(id: "box-a", units: [unit])
            store.openTerminal("box-a", "worker")
            let target = store.terminal!
            let send = Task { await store.chat.sendFirst(target, text: "  Original input\n", store: store, unit: unit) }
            for _ in 0..<1000 where runner.suspendedSend == nil { await Task.yield() }
            check(runner.suspendedSend != nil && store.chat.history.items.isEmpty)
            runner.suspendedSend?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string("message"), "operation_id": .string("operation")]))); runner.suspendedSend = nil
            await send.value
            let original = store.chat.inputs[0]
            let attachment = DraftAttachment(path: "/example/next.txt", name: "next.txt", size: 1, kind: "file")
            store.chat.draft = "Next edit\n"; store.chat.draftAttachments = [attachment]
            var row = QueuedMessage(id: "message", text: original.text, status: "pending", operation: "operation", conversation_revision: 0)
            for cycle in 0..<4 {
                row.status = "delivering"
                store.chat.observeQueue(MessageQueue(revision: cycle * 2 + 1, messages: [row]), target: target)
                check(!store.chat.canSubmit(target, store: store))
                row.status = "pending"
                row.error = CLIError(kind: "not_ready", code: "busy", message: "Waiting before input", details: .object(["attempt_id": .string("attempt-\(cycle)"), "input_outcome": .string("not_attempted")]))
                if cycle == 2 {
                    store.openTerminal("box-b", "other")
                    store.chat.draft = "Other draft"
                }
                store.chat.observeQueue(MessageQueue(revision: cycle * 2 + 2, messages: [row]), target: target)
                if cycle == 2 {
                    check(store.chat.draft == "Other draft" && store.chat.inputs.isEmpty)
                    store.openTerminal(target.host, target.target)
                }
                check(store.chat.canSubmit(target, store: store) && store.chat.inputs[0].phase == .queued)
                check(store.chat.inputs[0].id == original.id && store.chat.inputs[0].messageID == "message" && store.chat.inputs[0].operationID == "operation")
                check(store.chat.draft == "Next edit\n" && store.chat.draftAttachments == [attachment])
                check(runner.calls.filter { $0.first == "send" }.count == 1 && store.chat.history.items.isEmpty)
            }
            store.chat.send(target, store: store)
            for _ in 0..<1000 where runner.suspendedSend == nil { await Task.yield() }
            check(runner.suspendedSend != nil && runner.calls.filter { $0.first == "send" }.count == 2)
            runner.suspendedSend?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string("next"), "operation_id": .string("next-operation")]))); runner.suspendedSend = nil
            for _ in 0..<1000 where store.chat.isSending(target) { await Task.yield() }
            check(store.chat.inputs.last?.text == "Next edit\n" && store.chat.inputs.last?.attachments == [attachment])
            check(store.chat.inputs[0].phase == .queued && store.chat.inputs[0].id == original.id && store.chat.inputs.count == 2)
            store.chat.draft = "Later draft"
            row.status = "delivery_unknown"
            store.chat.observeQueue(MessageQueue(revision: 9, messages: [row]), target: target)
            row.status = "pending"
            store.chat.observeQueue(MessageQueue(revision: 10, messages: [row]), target: target)
            check(store.chat.canSubmit(target, store: store) && store.chat.inputs[0].phase == .unknown)
            row.status = "delivered"; row.native_event_id = "native-user"; row.session_id = "native-session"
            store.chat.observeQueue(MessageQueue(revision: 11, messages: [row]), target: target)
            check(store.chat.canSubmit(target, store: store) && store.chat.inputs[0].nativeEventID == "native-user")
        }
        print("Reservation compose: \(checks) checks passed")
    }
    @MainActor static func sheetRecovery() async {
        for runtime in ["claude", "codex"] {
            let runner = ReliabilityRunner()
            runner.sendReply = .local("not_ready", "Working")
            let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: runner)
            defer { store.shutdown() }
            let unit = Unit(name: "worker", runtime: runtime, activity: "idle")
            store.frames["box-a"] = HostStatus(id: "box-a", units: [unit])
            store.openTerminal("box-a", "worker")
            store.chat.draft = "  Same text\n"
            let message = UnitMessageDraft(host: "box-a", unit: unit)
            message.load(store: store); message.text = store.chat.draft
            await message.send(store: store)
            precondition(message.text == "  Same text\n" && store.chat.draft == message.text)
            precondition(message.receipt?.restoresDraft == false && message.receipt?.phase == .notAttempted)
            precondition(store.toast?.retry == nil, "Sheet failure must not offer a retry that consumes an equal independent composer draft")
            runner.sendReply = .success(.object(["result": .string("queued"), "message_id": .string("sheet-message")]))
            await message.send(store: store)
            precondition(store.chat.draft == "  Same text\n" && message.text.isEmpty && message.receipt?.phase == .queued)
            precondition(runner.calls.filter { $0.first == "send" && $0.contains("--queue") }.count == 2)
        }
        print("Message sheet recovery: 10 independent composer ownership checks passed")
    }
    @MainActor static func sendRecovery() async {
        for (runtime, first) in [("claude", false), ("codex", false), ("claude", true), ("codex", true)] {
            let runner = ReliabilityRunner()
            runner.suspendSend = true
            let store = AirshipStore(env: [:], runner: runner)
            defer { store.shutdown() }
            var unit = Unit(name: "worker", runtime: runtime, activity: "idle")
            unit.unit_id = "original-unit"; unit.launch_id = "original-launch"; unit.conversation_revision = 2
            store.frames["box-a"] = HostStatus(id: "box-a", units: [unit])
            store.openTerminal("box-a", "worker")
            let target = store.terminal!
            store.chat.draft = "  Exact ordinary text\n"
            if first { Task { await store.chat.sendFirst(target, text: "  Exact ordinary text\n", store: store, unit: unit) } }
            else { store.chat.send(target, store: store) }
            for _ in 0..<1000 where runner.suspendedSend == nil { await Task.yield() }
            precondition(runner.suspendedSend != nil)
            runner.suspendedSend?.resume(returning: .local("not_ready", "Working")); runner.suspendedSend = nil
            for _ in 0..<1000 where store.chat.isSending(target) { await Task.yield() }
            precondition(store.chat.draft == "  Exact ordinary text\n")
            precondition(store.toast?.retryLabel == "Send when ready" && store.toast?.retry != nil, "Not-ready input must offer explicit queued recovery")
            let input = store.chat.inputs.last!
            let retry = store.toast!.retry!
            store.chat.draft = "Next edit"
            retry()
            await Task.yield()
            precondition(runner.calls.filter { $0.first == "send" }.count == 1 && store.chat.draft == "Next edit")
            store.chat.draft = input.text
            retry()
            for _ in 0..<1000 where runner.suspendedSend == nil { await Task.yield() }
            precondition(runner.suspendedSend != nil && runner.calls.last?.contains("--queue") == true)
            precondition(store.chat.inputs.last?.id == input.id && runner.calls.last == input.command, "Retry must preserve captured command and local input identity")
            runner.suspendedSend?.resume(returning: .local("operation_outcome_unknown", "Unknown")); runner.suspendedSend = nil
            for _ in 0..<1000 where store.chat.isSending(target) { await Task.yield() }
            retry()
            await Task.yield()
            precondition(runner.calls.filter { $0.first == "send" }.count == 2 && store.chat.inputs.last?.phase == .unknown)
            store.closeTerminal()
            store.openTerminal("box-b", "missing")
            await UnitActions.run("box-b", Unit(name: "missing"), store, closing: true)
            precondition(store.terminal == nil, "Close must close the unchanged selected legacy detail even without a feed row")
        }
        print("Send recovery: 32 first/current exact-input, explicit retry, changed-draft, unknown-outcome and missing-row close checks passed")
    }
}
