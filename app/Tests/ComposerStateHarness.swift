import AppKit

@MainActor private final class ComposerRunner: CLIRunner {
    nonisolated let path: String? = "/synthetic/airship"
    var calls: [[String]] = []
    var hosts: [String?] = []
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(args); hosts.append(host)
        if args.first == "send" { return .success(.object(["result": .string("queued"), "message_id": .string("message-1"), "status": .string("pending")])) }
        if args.first == "unit-commands" { return .success(.object(["commands": .array([
            .object(["name": .string("resume"), "behavior": .string("unsupported")]),
            .object(["name": .string("review"), "behavior": .string("send")])
        ])])) }
        return .success()
    }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached process") }
    func count(_ command: String) -> Int { calls.filter { $0.first == command }.count }
}

@main struct ComposerStateHarness {
    @MainActor static func main() async throws {
        _ = NSApplication.shared; NSApp.setActivationPolicy(.prohibited)
        var checks = 0
        func check(_ value: @autoclosure () -> Bool, _ label: String) { precondition(value(), label); checks += 1 }
        let layout = PromptLayout()
        let font = NSFont.monospacedSystemFont(ofSize: 14, weight: .regular)
        let paragraph = String(repeating: "wrapped phrase ", count: 13)
        func height(_ text: String, width: CGFloat, cap: CGFloat = 144) -> CGFloat {
            layout.height(text: text, width: width, font: font, inset: 6, minimum: 60, maximum: cap)
        }
        let wide = height(paragraph, width: 1000), narrow = height(paragraph, width: 340)
        check(wide == 60 && narrow > wide && narrow < 144, "A narrower width grows the editor for a single paragraph")
        check(height(paragraph, width: 340, cap: 70) == 70, "Chat respects the viewport cap")
        check(height(paragraph, width: 100) == 144, "Long wrapped input reaches the scroll cap")
        let lines = "one\ntwo\nthree\nfour"
        check(height(lines + "\n", width: 340) > height(lines, width: 340), "A trailing blank line reserves space for the insertion point")
        check(height("", width: 100) == 60, "Clearing a tall prompt restores the minimum height")
        print("Prompt heights at widths 1000 and 340 pt: \(wide), \(narrow) pt")
        func settle(_ done: () -> Bool = { false }) async {
            for _ in 0..<2000 where !done() { await Task.yield() }
        }
        let shell = ShellState.shared
        let selected = shell.panel.id, page = shell.page, autofocus = shell.terminalAutofocus
        defer { shell.panel.id = selected; shell.page = page; shell.terminalAutofocus = autofocus }
        let suite = "composer-state-" + UUID().uuidString
        let prefs = UserDefaults(suiteName: suite)!
        defer { prefs.removePersistentDomain(forName: suite) }

        func unit(_ json: String) throws -> Unit { try JSONDecoder().decode(Unit.self, from: Data(json.utf8)) }
        func open(_ units: [Unit], _ name: String) -> (AirshipStore, ComposerRunner, TermTarget) {
            let runner = ComposerRunner()
            let store = AirshipStore(env: [:], runner: runner, preferences: prefs)
            store.inventory = [InventoryHost(id: "box-a", local: true), InventoryHost(id: "box-b")]
            store.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: units)
            store.openTerminal("box-a", name)
            return (store, runner, store.terminal!)
        }
        func actionable(_ store: AirshipStore, _ target: TermTarget) -> Bool {
            store.composerActions(target).contains { store.composerActionEnabled($0, target) }
        }

        let root = try unit(#"{"id":"box-a:root","name":"root","role":"orchestrator","process_kind":"session","runtime":"example","unit_id":"u-root","activity":"idle","caps":{"inbox":true,"oneshot":false}}"#)
        let child = try unit(#"{"id":"box-a:planner","name":"planner","host":"box-a","role":"orchestrator","process_kind":"session","runtime":"example","unit_id":"u-planner","launch_id":"launch-1","conversation_revision":0,"session_id":"first","parent":"box-a:u-root","activity":"working","caps":{"refresh":true,"inbox":true,"restart":true,"oneshot":false},"move":null}"#)
        do {
            let (store, runner, target) = open([root, child], "planner")
            let chat = store.chat
            chat.draft = "/tmp/synthetic"
            check(!chat.canSubmit(target, store: store), "Slash text waits for discovery")
            await chat.composerCommands.load(target, identity: ComposerCommands.identity(target, store: store), store: store)
            chat.draft = "/resume"
            check(!chat.canSubmit(target, store: store), "Send validation still blocks a known unsupported command")
            chat.send(target, store: store)
            chat.draft = "/tmp/synthetic"
            check(chat.canSubmit(target, store: store), "A literal path can send after discovery")
            chat.send(target, store: store)
            await settle { chat.inputs.last?.phase == .queued }
            let send = runner.calls.first { $0.first == "send" }
            check(runner.count("send") == 1 && send?.dropFirst(2).prefix(2).elementsEqual(["--text", "/tmp/synthetic"]) == true,
                  "Normal send passes the literal slash text through unchanged")
            store.shutdown()
        }
        do {
            let (store, runner, target) = open([root, child], "planner")
            check(store.canCompose(target) && store.composerState(target) == .ready, "A working child orchestrator is typeable with no click")
            store.chat.draft = "Continue with the next step"
            check(store.chat.canSubmit(target, store: store), "A working child orchestrator accepts a message")
            store.chat.send(target, store: store)
            store.chat.send(target, store: store)
            await settle { store.chat.inputs.last?.phase == .queued }
            check(runner.count("send") == 1 && store.chat.draft.isEmpty, "One message issues exactly one send")
            check(runner.calls.first { $0.first == "send" }?[1] == "u-planner", "The message is addressed to the open session")
            var renewed = child; renewed.session_id = "second"
            store.frames["box-a"]?.units = [root, renewed]
            check(store.canCompose(target), "A new session id keeps the composer")
            store.shutdown()
            let (fresh, _, reopened) = open([root, renewed], "planner")
            check(fresh.canCompose(reopened), "A fresh store keeps the composer")
            fresh.shutdown()
        }
        do {
            var agent = child; agent.role = "agent"; agent.caps = UnitCaps(inbox: false, oneshot: false)
            let (store, _, target) = open([root, agent], "planner")
            check(store.canCompose(target), "Inbox support does not gate typing")
            store.frames["box-a"]?.units?[1].caps = nil
            check(store.canCompose(target), "An agent without caps is typeable")
            store.frames["box-a"]?.units?[1].role = "lane"
            store.frames["box-a"]?.units?[1].process_kind = nil
            check(!store.canCompose(target), "A lane that reports neither caps nor a process kind is not typeable")
            store.shutdown()
        }
        var lane = child; lane.name = "build"; lane.unit_id = "u-build"; lane.role = "lane"; lane.caps = UnitCaps(oneshot: true)
        do {
            let (store, runner, target) = open([root, lane], "build")
            store.chat.draft = "Also cover the empty case"
            check(store.chat.canSubmit(target, store: store), "A lane started without a runner accepts a message")
            store.chat.send(target, store: store)
            await settle { store.chat.inputs.last?.phase == .queued }
            check(runner.calls.first { $0.first == "send" }?[1] == "u-build", "The message reaches the interactive lane")
            store.shutdown()
        }
        lane.process_kind = "runner"
        do {
            var command = lane; command.name = "tests"; command.unit_id = "u-tests"; command.parent = "u-build"; command.process_kind = "command"; command.runtime = nil; command.activity = "done"
            let (store, runner, target) = open([root, lane, command], "build")
            store.chat.draft = "Not for a lane"
            store.chat.send(target, store: store)
            let message = UnitMessageDraft(host: "box-a", unit: lane)
            message.text = "Not for a lane"
            await message.send(store: store)
            await settle()
            check(!store.canCompose(target) && runner.count("send") == 0, "A lane never receives a send")
            check(message.failure?.error?.hint == "Lane running. It works from its brief and can't receive messages." && message.text == "Not for a lane", "A refused lane message says why and keeps its text")
            check(store.composerActions(target) == [.messageOrchestrator, .openTerminal] && actionable(store, target), "A running lane offers its orchestrator and Terminal")
            store.terminalModes["box-a|root"] = true
            store.performComposerAction(.messageOrchestrator, target)
            check(store.terminal?.target == "root" && !store.showsTerminal(store.terminal!) && store.canCompose(store.terminal!), "Message Orchestrator opens the parent's chat")
            store.openTerminal("box-a", "tests")
            let tests = store.terminal!
            check(store.composerState(tests) == .finished && store.messageableParent(tests)?.unit.displayName == "root", "A lane's command reaches the orchestrator above the lane")
            store.frames["box-a"]?.units = [lane]
            check(store.composerActions(target) == [.openTerminal] && actionable(store, target), "An unavailable parent hides Message Orchestrator")
            store.performComposerAction(.openTerminal, target)
            check(store.showsTerminal(target), "Open Terminal switches the session")
            store.shutdown()
        }
        do {
            var remote = lane; remote.parent = "box-b:u-far"
            var far = root; far.name = "far"; far.unit_id = "u-far"
            let (store, _, target) = open([root, remote], "build")
            store.frames["box-b"] = HostStatus(id: "box-b", reachable: true, units: [far])
            check(store.messageableParent(target)?.host == "box-b", "A parent on another host is found")
            store.shutdown()
        }
        do {
            var stopped = child; stopped.activity = "stopped"
            let (store, runner, target) = open([root, stopped], "planner")
            check(!store.canCompose(target) && store.composerActions(target) == [.restart, .openTerminal], "A stopped child session offers Restart")
            store.performComposerAction(.restart, target)
            await settle { runner.count("restart") == 1 }
            check(runner.calls.first { $0.first == "restart" } == ["restart", "u-planner"], "Restart uses the existing command")
            store.frames["box-a"]?.reachable = false
            check(!store.composerActionEnabled(.restart, target) && actionable(store, target), "An unreachable stopped session still offers Terminal")
            stopped.role = "lane"; stopped.caps = nil; stopped.activity = "done"
            store.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [root, stopped])
            check(store.composerState(target) == .finished && !store.composerActions(target).contains(.restart) && actionable(store, target), "A finished lane does not offer Restart")
            store.shutdown()
        }
        do {
            let (store, runner, target) = open([root, child], "planner")
            store.chat.draft = "Kept while waiting"
            store.frames["box-a"]?.reachable = false
            check(store.canCompose(target) && !store.chat.canSubmit(target, store: store), "An offline host keeps the draft editable and blocks Send")
            check(store.composerMessage(target, state: store.composerState(target)) == "Can't reach \(store.label("box-a")). Your draft is kept." && store.composerActions(target) == [.retry], "Offline explains itself and offers Retry")
            store.chat.draft += " longer"
            store.chat.send(target, store: store)
            await settle()
            check(runner.count("send") == 0 && store.chat.draft == "Kept while waiting longer", "Offline Send keeps the draft")
            store.performComposerAction(.retry, target)
            await settle { !runner.calls.isEmpty }
            check(!runner.calls.isEmpty, "Retry reconnects")
            store.shutdown()
        }
        do {
            var moving = child; moving.move = MoveInfo(role: "source", to: "box-b", state: "active")
            let (store, runner, target) = open([root, moving], "planner")
            store.chat.draft = "Kept during the move"
            for activity in ["working", "stopped", "moving"] {
                store.frames["box-a"]?.units?[1].activity = activity
                check(store.canCompose(target) && !store.chat.canSubmit(target, store: store), "A move keeps the draft editable and blocks Send")
            }
            check(store.composerMessage(target, state: store.composerState(target)) == "Moving to \(store.label("box-b")). You can send when the move finishes." && store.composerActions(target) == [.openTerminal], "Moving names its destination")
            store.chat.send(target, store: store)
            await settle()
            check(runner.count("send") == 0 && store.chat.draft == "Kept during the move", "A move never sends")
            store.frames["box-a"]?.units = [root, child]
            check(store.chat.canSubmit(target, store: store), "Send returns when the move finishes")
            store.shutdown()
        }
        do {
            let (store, runner, target) = open([root, child], "planner")
            store.chat.draft = "Kept after closing"
            var replacement = child; replacement.unit_id = "u-replacement"
            var moving = child; moving.move = MoveInfo(role: "source", to: "box-b", state: "active")
            var stopped = child; stopped.activity = "stopped"
            for (last, units) in [(child, [root]), (child, [root, replacement]), (moving, [root]), (stopped, [root])] {
                store.frames["box-a"]?.units = [root, last]
                store.openTerminal("box-a", "planner")
                store.frames["box-a"]?.units = units
                check(store.composerState(target) == .missing && store.composerActions(target) == [.retry, .openTerminal] && actionable(store, target), "A session gone from its host's list offers Retry and Open Terminal")
                check(store.composerMessage(target, state: store.composerState(target)) == "This session is not listed on \(store.label("box-a")). Retry to check again.", "A session gone from its host's list explains itself")
                check(store.canCompose(target) == (last.activity != "stopped") && !store.chat.canSubmit(target, store: store), "A missing session keeps its typing rule and blocks Send")
            }
            store.chat.send(target, store: store)
            await settle()
            check(runner.count("send") == 0 && store.chat.draft == "Kept after closing", "A missing session never sends and keeps the draft")
            store.frames["box-a"]?.units = [root, child]
            store.openTerminal("box-a", "planner")
            check(store.composerState(target) == .ready && store.chat.canSubmit(target, store: store), "Send returns when the session is listed again")
            store.shutdown()
        }
        do {
            let store = AirshipStore(env: [:], runner: ComposerRunner(), preferences: prefs, feedsEnabled: true)
            store.inventory = [InventoryHost(id: "box-a", local: true)]
            store.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [root, child])
            store.openTerminal("box-a", "planner")
            let target = store.terminal!
            for phase in [ConnectionPhase.starting, .connecting, .reconnecting] {
                store.connection = phase
                check(store.composerState(target) == .connecting && store.canCompose(target) && !store.canSend(target) && actionable(store, target), "Startup says it is connecting before any failure")
            }
            store.feedState(false)
            check(store.connection == .reconnecting && store.composerState(target) == .offline, "A dropped connection is offline")
            store.connection = .connecting
            store.frames["box-a"]?.reachable = false
            check(store.composerState(target) == .offline, "An unreachable host is offline while connecting")
            store.frames["box-a"]?.reachable = true
            store.feedState(true)
            store.apply(.beat(id: "box-a", ts: 1))
            check(store.composerState(target) == .offline && !store.canSend(target), "A heartbeat leaves the cached conversation read-only")
            store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [root, child], history: []), ts: 2))
            check(store.composerState(target) == .ready, "The notice clears on a fresh host report")
            store.lastSeen["box-a"] = .distantPast
            check(store.composerState(target) == .offline, "A stale host is offline")
            store.apply(.beat(id: "box-a", ts: 3))
            check(store.composerState(target) == .ready, "A heartbeat renews a confirmed report within its generation")
            store.shutdown()
        }
        print("Composer state: \(checks) checks passed")
    }
}
