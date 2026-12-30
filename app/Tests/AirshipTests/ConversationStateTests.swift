import XCTest
@testable import Airship

@MainActor final class ConversationStateTests: XCTestCase {
    func testControlReceiptSettlesWithoutUserHistoryOrNextDraftConsumption() async throws {
        for runtime in ["claude", "codex"] {
            let cli = MockCLI(fixtures: nil)
            cli.useChatResponse("send", .success(.object(["result": .string("queued"), "message_id": .string("control"), "operation_id": .string("operation")])))
            cli.useChatResponse("transcript", .success(.object(["events": .array([]), "reason": .string("transcript_missing")])))
            let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: cli)
            defer { store.shutdown() }
            var unit = Unit(name: "worker", runtime: runtime, activity: "idle", session_id: "original")
            unit.unit_id = "unit"; unit.launch_id = "launch"; unit.conversation_revision = 0
            store.frames["studio"] = HostStatus(id: "studio", units: [unit])
            store.openTerminal("studio", "worker")
            let target = store.terminal!
            store.terminalModes[target.id] = false
            await store.chat.open(target, store: store)
            await store.chat.composerCommands.load(target, identity: ComposerCommands.identity(target, store: store), store: store)
            store.chat.draft = "/clear"
            XCTAssertTrue(store.chat.canSubmit(target, store: store))
            store.chat.send(target, store: store)
            for _ in 0..<1000 where store.chat.isSending(target) { await Task.yield() }
            XCTAssertEqual(store.chat.inputs.first?.phase, .queued)
            store.chat.draft = "Next exact input\n"
            let row = try JSONDecoder().decode(QueuedMessage.self, from: Data(#"{"id":"control","text":"/clear","status":"delivered","operation":"operation","session_id":"original","conversation_revision":0,"control_receipt":{"kind":"clear","session_id":"next","conversation_revision":1}}"#.utf8))
            store.chat.observeQueue(MessageQueue(revision: 1, messages: [row]), target: target)
            XCTAssertEqual(store.chat.inputs.first?.isControlled, true)
            XCTAssertNil(store.chat.inputs.first?.transcriptEvent)
            XCTAssertEqual(store.chat.inputs.first?.session, "original")
            XCTAssertEqual(store.chat.inputs.first?.conversationRevision, 0)
            XCTAssertTrue(store.chat.history.items.isEmpty)
            XCTAssertTrue(store.chat.queueProjection(unit).messages.isEmpty)
            XCTAssertTrue(store.chat.queueProjection(unit).inputs.isEmpty)
            XCTAssertTrue(store.chat.awaitingFirstTranscript)
            XCTAssertTrue(store.chat.canSubmit(target, store: store))
            XCTAssertEqual(store.chat.draft, "Next exact input\n")
            XCTAssertEqual(cli.calls.filter { $0.first == "send" }.count, 1)
        }
    }
    func testReservationReleaseKeepsAcceptedIdentityAndNextDraft() async {
        for runtime in ["claude", "codex"] {
            let cli = MockCLI(fixtures: nil)
            cli.useChatResponse("send", .success(.object(["result": .string("queued"), "message_id": .string("message"), "operation_id": .string("operation")])))
            let store = AirshipStore(env: [:], runner: cli)
            defer { store.shutdown() }
            var unit = Unit(name: "worker", runtime: runtime, activity: "idle")
            unit.unit_id = "unit"; unit.launch_id = "launch"; unit.conversation_revision = 0
            store.frames["studio"] = HostStatus(id: "studio", units: [unit])
            store.openTerminal("studio", "worker")
            let target = store.terminal!
            store.terminalModes[target.id] = false
            await store.chat.sendFirst(target, text: " Exact input\n", store: store, unit: unit)
            let input = store.chat.inputs.first
            store.chat.draft = "Next draft"
            var row = QueuedMessage(id: "message", text: " Exact input\n", status: "pending", operation: "operation", conversation_revision: 0)
            for cycle in 0..<4 {
                row.status = "delivering"
                store.chat.observeQueue(MessageQueue(revision: cycle * 2 + 1, messages: [row]), target: target)
                XCTAssertFalse(store.chat.canSubmit(target, store: store))
                row.status = "pending"
                row.error = CLIError(kind: "not_ready", code: "busy", details: .object(["attempt_id": .string("attempt-\(cycle)"), "input_outcome": .string("not_attempted")]))
                store.chat.observeQueue(MessageQueue(revision: cycle * 2 + 2, messages: [row]), target: target)
                XCTAssertTrue(store.chat.canSubmit(target, store: store))
                XCTAssertEqual(store.chat.inputs.first?.phase, .queued)
                XCTAssertEqual(store.chat.inputs.first?.id, input?.id)
                XCTAssertEqual(store.chat.inputs.first?.text, " Exact input\n")
                XCTAssertEqual(store.chat.draft, "Next draft")
                XCTAssertTrue(store.chat.history.items.isEmpty)
            }
        }
    }
    func testSelectionAndSessionRefreshPreserveDraftAndSlashState() async {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        store.openTerminal("studio", "worker")
        store.chat.draft = "/review docs/"
        store.chat.composerCommands.selected = 2
        store.chat.composerCommands.dismissed = store.chat.draft
        store.chat.persistDraft()
        store.openTerminal("box-a", "worker")
        XCTAssertEqual(store.chat.draft, "")
        store.chat.draft = "Other host"
        store.openTerminal("studio", "worker")
        XCTAssertEqual(store.chat.draft, "/review docs/")
        XCTAssertEqual(store.chat.composerCommands.selected, 2)
        XCTAssertEqual(store.chat.composerCommands.dismissed, "/review docs/")
        store.closeTerminal()
        store.openTerminal("studio", "worker")
        XCTAssertEqual(store.chat.draft, "/review docs/")
    }

    func testSendCompletionAfterSwitchClearsOnlyOriginalDraft() async {
        for success in [true, false] {
            for close in [false, true] {
                let runner = DeferredChatCLI()
                let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: runner)
                store.frames["studio"] = HostStatus(id: "studio", units: [Unit(name: "worker", role: "agent", runtime: "stub", activity: "idle")])
                store.openTerminal("studio", "worker")
                store.chat.draft = "Original"
                let original = store.terminal!
                store.chat.send(original, store: store)
                await runner.waitForSend()
                if close { store.closeTerminal() }
                else { store.openTerminal("box-a", "worker"); store.chat.draft = "Other host" }
                await runner.complete(success ? .success(.object(["result": .string("sent")])) : .local("busy", "Try later", hint: "Retry send"))
                for _ in 0..<1000 { if !store.chat.isSending(original) { break }; await Task.yield() }
                XCTAssertFalse(store.chat.isSending(original))
                if !close { XCTAssertEqual(store.chat.draft, "Other host"); XCTAssertNil(store.chat.sendFailure) }
                store.openTerminal("studio", "worker")
                XCTAssertEqual(store.chat.draft, success ? "" : "Original")
                XCTAssertEqual(store.chat.sendFailure != nil, !success)
                if !success { XCTAssertTrue(store.chat.failedSendCommand.contains("--queue")) }
            }
        }
    }

    func testQueueOwnerSurvivesSwitchAndRejectsForeignHigherRevision() async throws {
        let cli = MockCLI(fixtures: nil)
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: cli)
        defer { store.shutdown() }
        let rows = (1...20).map { QueuedMessage(id: "note-\($0)", text: "Older update", conversation_revision: 0) }
        let old = MessageQueue(unit: "older", revision: 40, messages: rows)
        let current = MessageQueue(unit: "current", revision: 0)
        let older = Unit(name: "older", queue: old, unit_id: "u-old", conversation_revision: 0)
        let active = Unit(name: "current", queue: current, unit_id: "u-new", conversation_revision: 0)
        store.frames["studio"] = HostStatus(id: "studio", units: [older, active])
        store.openTerminal("studio", "older")
        let previous = try XCTUnwrap(store.terminal)
        XCTAssertEqual(store.chat.queueProjection(older).messages.count, 20)
        XCTAssertTrue(store.chat.queueProjection(active).messages.isEmpty)
        store.openTerminal("studio", "current")
        let target = try XCTUnwrap(store.terminal)
        store.chat.draft = "Next question"
        store.chat.observeInputs(target: previous)
        store.chat.observeQueue(old, target: target)
        let payload = try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(old))
        cli.useChatResponse("queue", .success(payload))
        await store.chat.inspectQueue(target, store: store)
        XCTAssertTrue(store.chat.queueProjection(active).messages.isEmpty)
        XCTAssertEqual(store.chat.queueFailure?.code, "invalid_queue")
        XCTAssertEqual(store.chat.queue(nil), current)
        let next = MessageQueue(unit: "current", revision: 1, messages: [QueuedMessage(id: "next", conversation_revision: 0)])
        store.chat.observeQueue(next, target: target)
        XCTAssertEqual(store.chat.queueProjection(active).messages.map(\.id), ["next"])
        XCTAssertEqual(store.chat.draft, "Next question")
        store.openTerminal("studio", "older")
        XCTAssertEqual(store.chat.queue(older), old)
    }

    func testDeliveredQueueRowsStayHiddenAfterPagingAndSwitching() async {
        let cli = MockCLI(fixtures: nil)
        cli.useChatResponse("transcript", .success(.object(["session_id": .string("session"), "events": .array([])])))
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: cli)
        store.openTerminal("studio", "worker")
        let target = store.terminal!
        store.terminalModes[target.id] = false
        await store.chat.open(target, store: store)
        let snapshot = MessageQueue(revision: 2, messages: [QueuedMessage(id: "queued", text: "Exact message", status: "delivered", created: 1, delivered_at: 3, session_id: "session", native_event_id: "native")])
        store.chat.history.apply([TranscriptEvent(id: "native", ts: 2, kind: "user", text: "Exact message")])
        store.chat.observeQueue(MessageQueue(revision: 1, messages: [QueuedMessage(id: "unproven", text: "Exact message", status: "delivered", created: 1, delivered_at: 3)]), target: target)
        XCTAssertFalse(store.chat.queueProjection(nil).messages.contains { $0.id == "unproven" })
        store.chat.observeQueue(snapshot, target: target)
        XCTAssertTrue(store.chat.queueProjection(nil).messages.isEmpty)
        store.chat.history.reset(); store.chat.observeQueue(snapshot, target: target)
        XCTAssertTrue(store.chat.queueProjection(nil).messages.isEmpty)
        store.openTerminal("box-a", "worker")
        XCTAssertTrue(store.chat.queue(nil).messages?.isEmpty ?? true)
        store.openTerminal("studio", "worker")
        XCTAssertTrue(store.chat.queueProjection(nil).messages.isEmpty)
    }

    func testInterruptChordCannotMatchEscapeOrStop() {
        XCTAssertEqual(Shortcuts.find(.interruptTurn).scope, .chat)
        XCTAssertNotEqual(Shortcuts.find(.interruptTurn).chord, Shortcuts.find(.stop).chord)
        XCTAssertNotEqual(Shortcuts.find(.interruptTurn).chord, Shortcuts.find(.slashClose).chord)
        XCTAssertFalse(Shortcuts.terminalAppActions.contains(.interruptTurn))
    }
}

private actor DeferredChatCLI: CLIRunner {
    nonisolated let path: String? = "/mock/airship"
    private var pending: CheckedContinuation<Envelope, Never>?
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        if args.first == "send" { return await withCheckedContinuation { pending = $0 } }
        return .success()
    }
    func waitForSend() async { while pending == nil { await Task.yield() } }
    func complete(_ result: Envelope) { pending?.resume(returning: result); pending = nil }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { .success() }
}
