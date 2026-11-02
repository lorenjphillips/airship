import Foundation

@MainActor private final class ConversationRunner: CLIRunner {
    nonisolated let path: String?
    let root: URL
    let runtime: String
    var calls: [[String]] = []
    var callHosts: [String?] = []
    var pending: CheckedContinuation<Envelope, Never>?
    var queuePending: CheckedContinuation<Envelope, Never>?
    var transcriptPending: CheckedContinuation<Envelope, Never>?
    var actionPending: CheckedContinuation<Envelope, Never>?
    var attachPending: CheckedContinuation<Envelope, Never>?
    var attachCancelled = 0
    var startPending: CheckedContinuation<Envelope, Never>?
    var holdStart = false
    var operationPending: CheckedContinuation<Envelope, Never>?
    var holdOperation = false
    var showPending: CheckedContinuation<Envelope, Never>?
    var showCancelled = 0
    var peekPending: CheckedContinuation<Envelope, Never>?
    var peekCancelled = 0
    var configPending: CheckedContinuation<Envelope, Never>?
    var holdConfig = false
    var configCancelled = 0
    var movePending: CheckedContinuation<Envelope, Never>?
    var cancelledMoves = 0
    var holdActions = false
    var holdQueue = false
    var queue = MessageQueue()
    var operation = JSONValue.object([:])
    var modelsCancelled = 0
    let name: String
    var namespace = ""
    var unitID: String { namespace + "u-" + runtime }
    var launchID: String { namespace + "launch-" + runtime }
    var session: String { namespace + "native-" + runtime }
    init(path: String, root: URL, runtime: String) {
        self.path = path; self.root = root; self.runtime = runtime; name = "conversation-" + runtime
    }
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(args)
        callHosts.append(host)
        switch args.first {
        case "config":
            if holdConfig {
                let result = await withCheckedContinuation { configPending = $0 }
                if Task.isCancelled { configCancelled += 1 }
                return result
            }
            return .success(.object(["config": .object(["defaults": .object(["orchestrator_runtime": .string(runtime)])])]))
        case "models":
            do { try await Task.sleep(for: .seconds(20)) }
            catch { modelsCancelled += 1 }
            return .success()
        case "start":
            if holdStart { return await withCheckedContinuation { startPending = $0 } }
            var unit: [String: JSONValue] = ["host": .string("box-a"), "name": .string(name), "runtime": .string(runtime), "role": .string("orchestrator"), "activity": .string("starting"), "started": .number(100), "unit_id": .string(unitID), "launch_id": .string(launchID)]
            if runtime == "claude" { unit["session_id"] = .string(session) }
            return .success(.object(["unit": .object(unit)]))
        case "send": return await withCheckedContinuation { pending = $0 }
        case "show":
            let result = await withCheckedContinuation { showPending = $0 }
            if Task.isCancelled { showCancelled += 1 }
            return result
        case "peek":
            let result = await withCheckedContinuation { peekPending = $0 }
            if Task.isCancelled { peekCancelled += 1 }
            return result
        case "move":
            let result = await withCheckedContinuation { movePending = $0 }
            if Task.isCancelled { cancelledMoves += 1 }
            return result
        case "attach":
            let result = await withCheckedContinuation { attachPending = $0 }
            if Task.isCancelled { attachCancelled += 1 }
            return result
        case "stop", "close", "restart", "history":
            if holdActions { return await withCheckedContinuation { actionPending = $0 } }
            return .success()
        case "transcript": return await withCheckedContinuation { transcriptPending = $0 }
        case "queue":
            if holdQueue, args.count > 1, args[1] != "ls" { return await withCheckedContinuation { queuePending = $0 } }
            if args.count > 3, let index = queue.messages?.firstIndex(where: { $0.id == args[3] }) {
                if args[1] == "edit", let flag = args.firstIndex(of: "--text") { queue.messages?[index].text = args[flag + 1] }
                if args[1] == "cancel" { queue.messages?.remove(at: index) }
                queue.revision = (queue.revision ?? 0) + 1
            }
            return .success(try! JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(queue)))
        case "operation":
            if holdOperation { return await withCheckedContinuation { operationPending = $0 } }
            return .success(.object(["operation": operation]))
        default: return .success()
        }
    }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached process") }
    var directory: URL { root.appendingPathComponent(unitID) }
    var transcript: URL { directory.appendingPathComponent("transcript.json") }
    func callsOnDisk(_ folder: URL? = nil) -> [[String: Any]] {
        ((try? FileManager.default.contentsOfDirectory(at: (folder ?? directory).appendingPathComponent("calls"), includingPropertiesForKeys: nil)) ?? []).compactMap { try? JSONSerialization.jsonObject(with: Data(contentsOf: $0)) as? [String: Any] }
    }
}

@main struct ConversationLifecycleHarness {
    @MainActor static func main() async throws {
        guard let fixture = ProcessInfo.processInfo.environment["AIRSHIP_CONVERSATION_FIXTURE"], let directory = ProcessInfo.processInfo.environment["AIRSHIP_CONVERSATION_ROOT"] else { preconditionFailure("Contained fixture missing") }
        let root = URL(fileURLWithPath: directory)
        var checks = 0
        func check(_ value: @autoclosure () -> Bool, _ label: String) { precondition(value(), label); checks += 1 }
        func until(_ label: String, _ predicate: () -> Bool) async throws {
            let deadline = Date().addingTimeInterval(5)
            while !predicate(), Date() < deadline { try await Task.sleep(for: .milliseconds(10)) }
            check(predicate(), label)
        }
        for runtime in ["claude", "codex"] {
            let suite = "conversation-lifecycle-" + UUID().uuidString
            let prefs = UserDefaults(suiteName: suite)!
            defer { prefs.removePersistentDomain(forName: suite) }
            let runner = ConversationRunner(path: fixture, root: root, runtime: runtime)
            try FileManager.default.createDirectory(at: runner.directory, withIntermediateDirectories: true)
            if runtime == "claude" { try runner.session.write(to: runner.directory.appendingPathComponent("expected"), atomically: false, encoding: .utf8) }
            let store = AirshipStore(env: [:], runner: runner, preferences: prefs)
            store.inventory = [InventoryHost(id: "box-a", local: true)]
            store.chat = ChatSession(draftPreferences: prefs)
            store.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [])
            store.beginNew(host: "box-a", folder: "/workspace/project")
            let launch = store.pendingSession!
            let exact = "  First exact message\nwith another line."
            launch.text = exact
            await launch.resolution?.value
            check(!FileManager.default.fileExists(atPath: runner.transcript.path), "No native transcript is pre-created")
            let sending = Task { await store.launchDraft(launch) }
            try await until("First send bypasses optional roster and transcript", { runner.pending != nil })
            let target = launch.target!
            let firstRequest = runner.calls.first { $0.first == "send" }!
            check(firstRequest[1] == runner.unitID && firstRequest.firstIndex(of: "--launch-id").map { firstRequest[$0 + 1] } == runner.launchID, "First input captures immutable unit and exact launch fence")
            check(!store.launchBusy && !runner.calls.contains { $0.first == "wait" }, "New is released before input acceptance")
            check(store.chat.draft.isEmpty && store.chat.inputs.last?.phase == .submitting && store.chat.inputs.last?.text == exact, "Local request has exact text and is not accepted yet")
            await store.chat.open(target, store: store)
            try await until("Missing transcript starts exactly one follower", { runner.callsOnDisk().count == 2 })
            try await until("Expected first transcript absence is a neutral waiting state", { store.chat.awaitingFirstTranscript })
            check(store.chat.history.items.isEmpty, "Expected native ID is not a conversation")
            store.chat.draft = "Next draft edited during acceptance"
            let nextFile = DraftAttachment(path: "/synthetic/next.txt", name: "next.txt", size: 8, kind: "file")
            store.chat.keepAttachment(nextFile, target: target)
            let identity = store.chat.sessionIdentity(target, store: store)
            for _ in 0..<20 { store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: []), ts: nil)) }
            await store.chat.open(target, store: store, restarting: false)
            check(store.canCompose(target) && !store.canSend(target) && store.chat.sessionIdentity(target, store: store) == identity, "Missing feed rows retain selection, editing and expected identity")
            check(runner.callsOnDisk().count == 2, "Repeated missing frames never spin readers")
            runner.pending?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string("message-1"), "status": .string("pending")])))
            runner.pending = nil; await sending.value
            check(store.chat.inputs.last?.phase == .queued && store.chat.draft == "Next draft edited during acceptance" && store.chat.draftAttachments == [nextFile], "Accepted first message preserves next text and attachments")
            store.beginNew(host: "box-a")
            check(store.pendingSession != nil, "New remains usable while prior message is queued")
            store.openTerminal(target.host, target.target)
            await store.chat.open(target, store: store)
            let created = Date().timeIntervalSince1970 - 3600
            let events: [[String: Any]] = [["id": "old-user", "kind": "user", "text": exact, "ts": created - 1], ["id": "new-user", "kind": "user", "text": exact, "ts": created + 1], ["id": "first-reply", "kind": "assistant", "text": "First streamed reply", "ts": created + 2]]
            let staged = runner.directory.appendingPathComponent("transcript.next")
            try JSONSerialization.data(withJSONObject: ["session_id": runner.session, "events": events, "cursor": "native:1"]).write(to: staged)
            try FileManager.default.moveItem(at: staged, to: runner.transcript)
            runner.queue = MessageQueue(revision: 2, messages: [QueuedMessage(id: "message-1", text: exact, status: "delivered", created: created, delivered_at: created + 1, session_id: runner.session, operation: "operation-1", native_event_id: "new-user")])
            let unit = Unit(name: runner.name, role: "orchestrator", runtime: runtime, activity: "working", session_id: runner.session, started: 100, queue: runner.queue, unit_id: runner.unitID, launch_id: runner.launchID)
            store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [unit]), ts: nil))
            try await until("First user and assistant arrive through the production follower", { store.chat.history.items.contains { $0.id == "first-reply" } })
            check(store.chat.inputs.last?.transcriptEvent == "new-user", "Receipt matches exact native user event identity, excluding old identical text")
            check(store.chat.visibleQueueMessages(unit).isEmpty, "Exact native acknowledgment removes the delivered queue projection without requiring another feed frame")
            check(store.chat.draft == "Next draft edited during acceptance" && store.chat.draftAttachments == [nextFile], "First reply never clears next draft")
            store.closeTerminal(); store.openTerminal(target.host, target.target)
            await store.chat.open(target, store: store)
            try await until("Reopen restores the same native history", { store.chat.history.items.contains { $0.id == "first-reply" } })
            check(store.chat.inputs.last?.messageID == "message-1" && store.chat.draftAttachments == [nextFile], "Reopen preserves receipt and attachment identity")
            let nativeBytes = try Data(contentsOf: runner.transcript)
            store.chat.close(); store.chat = ChatSession(draftPreferences: prefs)
            try FileManager.default.removeItem(at: runner.transcript)
            await store.chat.open(target, store: store)
            try await until("An established source can report missing after relaunch", { store.chat.unavailable != nil && !store.chat.loading })
            check(!store.chat.awaitingFirstTranscript, "Persisted authentic binding distinguishes a lost source from first-message waiting")
            try nativeBytes.write(to: staged); try FileManager.default.moveItem(at: staged, to: runner.transcript)
            try await until("Restored established source retains original history", { store.chat.history.items.contains { $0.id == "first-reply" } })
            store.chat.send(target, store: store)
            try await until("Continued message reaches submission", { runner.pending != nil })
            var unknown = Envelope.local("not_submitted", "Native receipt has not arrived", hint: "Inspect original operation")
            unknown.error?.details = .object(["operation_id": .string("operation-2"), "inspect": .string("airship operation show operation-2")])
            runner.pending?.resume(returning: unknown); runner.pending = nil
            try await until("Unknown send becomes inspectable", { !store.chat.sending })
            let attempted = store.chat.inputs.last!
            check(attempted.phase == .unknown && attempted.attachments == [nextFile] && store.chat.sendUncertain, "Real not_submitted outcome retains exact input and fences replay")
            check(store.chat.draft.isEmpty && store.chat.draftAttachments.isEmpty, "Unknown input is preserved only in its receipt, never restored as an editable duplicate")
            runner.queue = MessageQueue(revision: 3, messages: [QueuedMessage(id: "message-2", text: attempted.text, status: "pending", created: created + 3, operation: "operation-2")])
            store.chat.observeQueue(runner.queue, target: target)
            check(store.chat.inputs.last?.phase == .unknown && store.chat.sendUncertain, "An old pending row cannot reopen an uncertain message")
            let count = runner.calls.filter { $0.first == "send" }.count
            store.chat.send(target, store: store)
            await Task.yield()
            check(runner.calls.filter { $0.first == "send" }.count == count, "Unknown input is never resent")
            store.chat.close()
            store.chat = ChatSession(draftPreferences: prefs)
            store.chat.selectDraft(target, store: store)
            check(store.chat.sendUncertain && store.chat.inputs.last?.operationID == "operation-2", "Relaunch retains operation and replay fence")
            runner.operation = .object(["id": .string("operation-2"), "phase": .string("succeeded"), "outcome": .string("confirmed"), "result": .object(["result": .string("sent"), "message_id": .string("message-2")])])
            runner.queue.messages = [QueuedMessage(id: "message-2", text: attempted.text, status: "delivered", created: created + 3, delivered_at: created + 4, session_id: runner.session, operation: "operation-2")]
            await store.chat.inspectInput(attempted, target: target, store: store)
            check(store.chat.inputs.last?.phase == .delivered && !store.chat.sendUncertain && runner.calls.filter { $0.first == "send" }.count == count, "Inspection reconciles the same durable message without input")
            check(store.chat.draft.isEmpty, "Late delivery confirmation cannot leave a duplicate original ready to send")
            await store.chat.open(target, store: store)
            store.chat.draft = "Receipt wins a delayed response"
            store.chat.send(target, store: store)
            try await until("Delayed send reaches reply gate", { runner.pending != nil })
            let fast = QueuedMessage(id: "message-3", text: "Receipt wins a delayed response", status: "delivered", created: created + 5, delivered_at: created + 6, session_id: runner.session, operation: "operation-3")
            runner.queue = MessageQueue(revision: 4, messages: [fast])
            store.chat.observeQueue(runner.queue, target: target)
            runner.pending?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string("message-3")]))); runner.pending = nil
            try await until("Delayed completion settles", { !store.chat.sending })
            check(store.chat.inputs.last?.phase == .delivered && store.chat.inputs.last?.hostCreated == fast.created, "A late queued completion cannot overwrite an observed durable receipt")
            store.chat.draft = "Original queued edit"
            store.chat.send(target, store: store)
            try await until("Queue edit send reaches reply gate", { runner.pending != nil })
            runner.pending?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string("message-4")]))); runner.pending = nil
            try await until("Queue edit acceptance settles", { !store.chat.sending })
            let pending = QueuedMessage(id: "message-4", text: "Original queued edit", status: "pending", created: created + 7, operation: "operation-4")
            runner.queue = MessageQueue(revision: 5, messages: [pending])
            await store.chat.inspectQueue(target, store: store)
            check(!store.chat.visibleInputs(unit).contains { $0.messageID == pending.id }, "Host queue owns the accepted row without duplicate local progress")
            store.chat.queueEditText = "Edited queued text"
            store.chat.changeQueue("edit", message: pending, target: target, store: store)
            try await until("Queue edit completes", { !store.chat.queueBusy })
            check(store.chat.inputs.last?.queuedText == "Edited queued text" && store.chat.inputs.last?.text == "Original queued edit", "Queue edits reconcile dispatched text while retaining original intent")
            runner.queue.revision = 7
            runner.queue.messages?[0].status = "delivered"
            runner.queue.messages?[0].session_id = runner.session
            runner.queue.messages?[0].delivered_at = created + 8
            runner.queue.messages?[0].native_event_id = "edited-user"
            await store.chat.inspectQueue(target, store: store)
            let editedEvents = events + [["id": "edited-user", "kind": "user", "text": "Edited queued text", "ts": created + 8]]
            try JSONSerialization.data(withJSONObject: ["session_id": runner.session, "events": editedEvents, "cursor": "native:2"]).write(to: staged)
            check(rename(staged.path, runner.transcript.path) == 0, "Synthetic transcript replacement remains inside fixture")
            try await until("Edited message reconciles exact native delivery", { store.chat.inputs.last?.transcriptEvent == "edited-user" })
            store.chat.draft = "Cancel this queued message"
            store.chat.send(target, store: store)
            try await until("Cancellation send reaches reply gate", { runner.pending != nil })
            runner.pending?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string("message-5")]))); runner.pending = nil
            try await until("Cancellation message is accepted", { !store.chat.sending })
            let cancel = QueuedMessage(id: "message-5", text: "Cancel this queued message", status: "pending", created: created + 9, operation: "operation-5")
            runner.queue = MessageQueue(revision: 8, messages: [cancel])
            await store.chat.inspectQueue(target, store: store)
            store.chat.changeQueue("cancel", message: cancel, target: target, store: store)
            try await until("Queue cancellation completes", { !store.chat.queueBusy })
            check(store.chat.inputs.last?.phase == .cancelled && !store.chat.visibleInputs(unit).contains { $0.messageID == cancel.id }, "Confirmed cancellation retires queued progress without claiming delivery")
            store.chat.draft = "Acceptance needs inspection"
            store.chat.send(target, store: store)
            try await until("Acceptance-unknown send reaches reply gate", { runner.pending != nil })
            var acceptanceUnknown = Envelope.local("operation_outcome_unknown", "Acceptance response was lost")
            acceptanceUnknown.error?.details = .object(["operation_id": .string("operation-6")])
            runner.pending?.resume(returning: acceptanceUnknown); runner.pending = nil
            try await until("Acceptance uncertainty persists", { !store.chat.sending })
            store.chat.close(); store.chat = ChatSession(draftPreferences: prefs); store.chat.selectDraft(target, store: store)
            runner.operation = .object(["id": .string("operation-6"), "phase": .string("succeeded"), "result": .object(["result": .string("queued"), "message_id": .string("message-6")])])
            runner.queue = MessageQueue(revision: 10, messages: [QueuedMessage(id: "message-6", text: "Acceptance needs inspection", status: "pending", created: created + 10, operation: "operation-6")])
            let uncertainAcceptance = store.chat.inputs.last!
            let sendsBeforeInspection = runner.calls.filter { $0.first == "send" }.count
            await store.chat.inspectInput(uncertainAcceptance, target: target, store: store)
            check(store.chat.inputs.last?.phase == .queued && !store.chat.sendUncertain && store.chat.draft.isEmpty, "Authoritative never-attempted acceptance recovers after relaunch without restoring duplicate text")
            check(runner.calls.filter { $0.first == "send" }.count == sendsBeforeInspection, "Acceptance inspection never reissues input")
            store.chat.draft = "Draft predating this client"
            store.chat.inputs = []
            store.chat.sendFailure = nil
            runner.queue.messages = [QueuedMessage(id: "prior-client-message", text: "Previously accepted input", status: "delivery_unknown", created: created, session_id: runner.session, operation: "prior-client-operation")]
            await store.chat.inspectQueue(target, store: store)
            check(store.chat.queue(nil).messages?.first?.id == "prior-client-message" && store.chat.inputs.isEmpty, "Accepted host row remains inspectable without fabricating a local send")
            check(store.chat.draft == "Draft predating this client" && !store.chat.canSubmit(target, store: store), "Older client unknown queue preserves draft and blocks duplicate input")
            runner.queue.revision = 11
            runner.queue.messages?[0].status = "delivered"
            var latestUnit = unit; latestUnit.queue = runner.queue
            store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [latestUnit]), ts: nil))
            check(store.chat.queue(latestUnit).revision == 11 && store.chat.canSubmit(target, store: store), "Newer delivered feed supersedes inspected unknown snapshot without another read")
            let refusedText = "Exact\ttext with trailing spaces  \n"
            store.chat.draft = refusedText
            store.chat.send(target, store: store)
            try await until("Pre-effect refusal reaches response gate", { runner.pending != nil })
            runner.pending?.resume(returning: .local("busy", "Launch changed before input acceptance")); runner.pending = nil
            try await until("Pre-effect refusal restores original draft", { !store.chat.sending })
            let retryIdentity = store.chat.inputs.last?.id
            check(store.chat.draft == refusedText && store.chat.inputs.last?.phase == .notAttempted && !store.chat.sendUncertain, "Launch-fence refusal preserves every input byte without claiming acceptance")
            store.chat.send(target, store: store)
            try await until("Explicit pre-effect retry reaches response gate", { runner.pending != nil })
            check(store.chat.inputs.last?.id == retryIdentity, "Explicit confirmed-not-attempted retry retains the local message identity")
            runner.pending?.resume(returning: .local("busy", "Launch changed before input acceptance")); runner.pending = nil
            try await until("Explicit pre-effect retry settles", { !store.chat.sending })
            for lostResponse in [false, true] {
                let suffix = lostResponse ? "lost" : "external"
                let messageID = "cancel-" + suffix, operationID = "cancel-send-" + suffix
                store.chat.draft = "Cancel receipt " + suffix
                store.chat.send(target, store: store)
                try await until("Cancellable message reaches response gate", { runner.pending != nil })
                runner.pending?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string(messageID), "operation_id": .string(operationID)]))); runner.pending = nil
                try await until("Acceptance saves original operation before any queue frame", { !store.chat.sending })
                check(store.chat.inputs.last?.operationID == operationID, "Successful acceptance preserves durable operation identity before queue observation")
                runner.queue = MessageQueue(revision: lostResponse ? 15 : 14, messages: [])
                if lostResponse {
                    runner.holdQueue = true
                    store.chat.changeQueue("cancel", message: QueuedMessage(id: messageID, status: "pending"), target: target, store: store)
                    try await until("Cancellation reaches controlled response gate", { runner.queuePending != nil })
                    runner.queuePending?.resume(returning: .local("operation_outcome_unknown", "Cancel response lost")); runner.queuePending = nil; runner.holdQueue = false
                    try await until("Lost cancellation response settles", { !store.chat.queueBusy })
                } else { store.chat.observeQueue(runner.queue, target: target) }
                check(store.chat.inputs.last?.phase == .queued, "Queue omission alone never confirms cancellation")
                store.chat.close(); store.chat = ChatSession(draftPreferences: prefs); store.chat.selectDraft(target, store: store)
                let canceledInput = store.chat.inputs.last!
                runner.operation = .object(["id": .string(operationID), "command": .string("send"), "phase": .string("cancelled"), "outcome": .string("confirmed"), "result": .object(["result": .string("cancelled"), "message_id": .string(messageID), "status": .string("cancelled")])])
                let sendCount = runner.calls.filter { $0.first == "send" }.count
                await store.chat.inspectInput(canceledInput, target: target, store: store)
                check(store.chat.inputs.last?.phase == .cancelled && store.chat.draft.isEmpty && runner.calls.filter { $0.first == "send" }.count == sendCount, "Original operation proves cancellation after relaunch without restoring or replaying text")
                store.chat.draft = "Draft predating this client"
            }
            let sendsBeforeLegacy = runner.calls.filter { $0.first == "send" }.count
            var replacement = latestUnit; replacement.unit_id = "replacement-" + runtime; replacement.launch_id = "replacement-launch"
            store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [replacement]), ts: nil))
            store.chat.send(target, store: store)
            check(store.unitForDisplay(target)?.unit_id == runner.unitID && !store.chat.canSubmit(target, store: store) && runner.pending == nil, "Name reuse preserves original mounted draft and rejects immediate keyboard Send")
            store.frames[target.host]?.units = [latestUnit]
            store.openTerminal(target.host, target.target)
            store.chat.selectDraft(target, store: store)
            var restarted = latestUnit; restarted.launch_id = "restart-" + runtime
            store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [restarted]), ts: nil))
            store.chat.send(target, store: store)
            check(!store.chat.canSubmit(target, store: store) && runner.pending == nil, "Restart cannot capture a draft before projection selection catches up")
            store.frames[target.host]?.units = [latestUnit]
            store.openTerminal(target.host, target.target); store.chat.selectDraft(target, store: store)
            let retained = ConversationInput(text: "Original recovery", command: ["send", runner.unitID], session: runner.session, messageID: "retained-message", operationID: "retained-operation", unitID: runner.unitID, launchID: runner.launchID, phase: .unknown)
            store.chat.inputs = [retained]
            runner.operation = .object(["id": .string("retained-operation"), "phase": .string("waiting")])
            runner.queue = MessageQueue(revision: 16, messages: [QueuedMessage(id: "retained-message", text: retained.text, status: "delivery_unknown", operation: "retained-operation")])
            await store.chat.inspectInput(retained, target: target, store: store)
            check(runner.calls.last?.prefix(3) == ["queue", "ls", runner.unitID][...], "Recovery reads use the captured immutable owner")
            store.chat.inputs = []; store.chat.sendFailure = nil
            runner.holdQueue = true
            store.chat.changeQueue("cancel", message: runner.queue.messages![0], target: target, store: store)
            try await until("Queue cancellation waits for response", { runner.queuePending != nil })
            let legacy = TermTarget(host: "box-a", target: "legacy-" + runtime, title: "legacy-" + runtime)
            let legacyDirectory = root.appendingPathComponent(legacy.target)
            try FileManager.default.createDirectory(at: legacyDirectory, withIntermediateDirectories: true)
            try "legacy-session".write(to: legacyDirectory.appendingPathComponent("expected"), atomically: false, encoding: .utf8)
            runner.queue = MessageQueue(revision: 1, messages: [QueuedMessage(id: "legacy-pending", text: "Already accepted", status: "pending", created: created, operation: "legacy-operation")])
            let legacyUnit = Unit(name: legacy.target, role: "orchestrator", runtime: runtime, activity: "idle", session_id: "legacy-session", started: 100, queue: runner.queue)
            store.frames[legacy.host]?.units = [legacyUnit]
            store.openTerminal(legacy.host, legacy.target)
            store.chat.selectDraft(legacy, store: store)
            store.chat.draft = "Other conversation draft"
            runner.queuePending?.resume(returning: .success(.object(["revision": .number(17), "messages": .array([])]))); runner.queuePending = nil; runner.holdQueue = false
            try await until("Original queue mutation completes after selection changes", { !store.chat.queueBusy })
            check(store.chat.draft == "Other conversation draft" && store.chat.queue(legacyUnit).revision == 1, "Late mutation cannot replace another conversation projection")
            store.frames[target.host]?.units = [latestUnit, legacyUnit]
            store.openTerminal(target.host, target.target); store.chat.selectDraft(target, store: store)
            check(store.chat.queue(latestUnit).revision == 17, "Original queue snapshot survives selection change")
            store.chat.close(); store.chat = ChatSession(draftPreferences: prefs)
            store.openTerminal(legacy.host, legacy.target)
            await store.chat.open(legacy, store: store)
            try await until("Old-client pending conversation has no native history", { store.chat.unavailable != nil && !store.chat.loading })
            check(store.chat.inputs.isEmpty && store.chat.queue(legacyUnit).messages?.map(\.id) == ["legacy-pending"], "Old accepted row has one authoritative representation without a fabricated local record")
            store.chat.draft = "A separate fresh draft"
            check(store.chat.canSubmit(legacy, store: store), "Pending old-client input does not freeze next draft Send")
            store.beginNew(host: "box-a")
            check(store.pendingSession != nil && runner.calls.filter { $0.first == "send" }.count == sendsBeforeLegacy, "New remains usable and old pending input is never replayed")
            store.chat.close()
            let savedDrafts = ConversationDrafts(defaults: prefs); savedDrafts.configure(durable: true)
            let oldAttempt = ConversationInput(text: "Retained old attempt", command: ["send", legacy.target], session: "original-native", operationID: "old-operation", phase: .unknown)
            savedDrafts.put(.init(text: "Old next draft", session: "original-native", inputs: [oldAttempt]), key: legacy.id)
            var newLegacy = legacyUnit; newLegacy.unit_id = "replacement-legacy"; newLegacy.launch_id = "replacement-launch"; newLegacy.session_id = "different-native"
            store.frames[legacy.host]?.units = [newLegacy]
            store.chat = ChatSession(draftPreferences: prefs); store.openTerminal(legacy.host, legacy.target); store.chat.selectDraft(legacy, store: store)
            check(store.chat.inputs.first?.operationID == "old-operation" && store.chat.inputs.first?.unitID == nil && !store.chat.canSubmit(legacy, store: store), "Ambiguous legacy uncertainty stays discoverable without acquiring replacement ownership")
            let readsBefore = runner.calls.filter { $0.first == "queue" }.count
            runner.operation = .object(["id": .string("old-operation"), "phase": .string("waiting")])
            await store.chat.inspectInput(store.chat.inputs[0], target: legacy, store: store)
            check(runner.calls.filter { $0.first == "queue" }.count == readsBefore && store.chat.inputs.first?.operationID == "old-operation", "Legacy recovery inspects original operation without reading replacement queue")
            var capturedStart = newLegacy; capturedStart.unit_id = "captured-start-" + runtime; capturedStart.launch_id = "captured-launch"
            store.chat.keepFirstDraft("Captured first input", target: legacy, store: store, unit: capturedStart)
            let capturedSend = Task { await store.chat.sendFirst(legacy, text: "Captured first input", store: store, unit: capturedStart) }
            try await until("Offscreen first input reaches its captured unit", { runner.pending != nil })
            let capturedRequest = runner.calls.last { $0.first == "send" }!
            check(capturedRequest[1] == capturedStart.unit_id && capturedRequest.last == "captured-launch", "First input follows the returned start identity even when another same-name projection is mounted")
            runner.pending?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string("captured-message")]))); runner.pending = nil
            await capturedSend.value
            check(store.chat.inputs.first?.operationID == "old-operation" && store.chat.draft == "Old next draft", "Offscreen first acceptance cannot replace retained uncertainty or next draft")
            store.shutdown()
            try await until("Owned transcript children stop on shutdown", { (runner.callsOnDisk() + runner.callsOnDisk(legacyDirectory)).allSatisfy { row in guard let pid = row["pid"] as? Int32 else { return false }; return kill(pid, 0) != 0 } })
            replacement.session_id = nil; replacement.queue = MessageQueue(revision: 0, messages: [])
            let replacementKey = target.host + "|unit:" + replacement.unit_id!
            let readingDrafts = ConversationDrafts(defaults: prefs)
            readingDrafts.configure(durable: true)
            readingDrafts.put(.init(text: "Replacement saved draft", attachments: [nextFile]), key: replacementKey)
            let readingStore = AirshipStore(env: [:], runner: runner, preferences: prefs)
            readingStore.chat = ChatSession(draftPreferences: prefs)
            readingStore.frames[target.host] = HostStatus(id: target.host, reachable: true, units: [latestUnit])
            readingStore.openTerminal(target.host, target.target)
            readingStore.chat.draft = "Original next draft"
            readingStore.chat.inputs = [retained]
            await readingStore.chat.open(target, store: readingStore)
            try await until("Original reader owns its native history", { readingStore.chat.history.items.contains { $0.id == "first-reply" } })
            let heldPage = Task { await readingStore.chat.latest(target, store: readingStore) }
            try await until("Old page is suspended before explicit replacement selection", { runner.transcriptPending != nil })
            readingStore.apply(.host(id: target.host, status: HostStatus(id: target.host, reachable: true, units: [replacement]), ts: nil))
            readingStore.openTerminal(target.host, target.target)
            runner.transcriptPending?.resume(returning: .success(.object(["session_id": .string(runner.session), "events": .array([.object(["id": .string("late-old-page"), "kind": .string("user"), "text": .string("Old page")])])]))); runner.transcriptPending = nil
            await heldPage.value
            check(!readingStore.chat.history.items.contains { $0.id == "late-old-page" } && readingStore.chat.sessionIdentity(target, store: readingStore).isEmpty, "A held old page cannot bind the explicitly selected same-name replacement before its open task")
            var lateEvents = events
            lateEvents.append(["id": "late-old-event", "kind": "assistant", "text": "Old stream event"])
            try JSONSerialization.data(withJSONObject: ["session_id": runner.session, "events": lateEvents]).write(to: staged)
            check(rename(staged.path, runner.transcript.path) == 0, "Late old stream event remains contained")
            try await until("Explicit replacement selection terminates old owned processes before another open task", { runner.callsOnDisk().allSatisfy { row in guard let pid = row["pid"] as? Int32 else { return false }; return kill(pid, 0) != 0 } })
            check(!readingStore.chat.history.items.contains { $0.id == "late-old-event" } && readingStore.chat.inputs.isEmpty && readingStore.chat.draft == "Replacement saved draft" && readingStore.chat.draftAttachments == [nextFile], "Late old stream cannot replace the selected draft or acquire original inputs")
            readingDrafts.configure(durable: false); readingDrafts.configure(durable: true)
            check(readingDrafts.get(replacementKey).boundSession == nil && readingDrafts.get(target.host + "|unit:" + runner.unitID).inputs?.first?.operationID == retained.operationID, "Persisted replacement binding and original pending scope remain separate")
            readingStore.shutdown()
            let generationRunner = ConversationRunner(path: fixture, root: root, runtime: runtime)
            generationRunner.namespace = "generation-"
            try FileManager.default.createDirectory(at: generationRunner.directory, withIntermediateDirectories: true)
            let generationStore = AirshipStore(env: [:], runner: generationRunner, preferences: prefs)
            generationStore.inventory = [InventoryHost(id: "box-a", local: true)]
            generationStore.chat = ChatSession(draftPreferences: prefs)
            var generationUnit = Unit(name: generationRunner.name, role: "orchestrator", runtime: runtime, activity: "idle", unit_id: generationRunner.unitID, launch_id: generationRunner.launchID, conversation_revision: 0)
            if runtime == "claude" { generationUnit.session_id = generationRunner.session }
            let generationIdentity = generationRunner.directory.appendingPathComponent("identity.json")
            try JSONSerialization.data(withJSONObject: ["unit_id": generationRunner.unitID, "launch_id": generationRunner.launchID, "conversation_revision": 0, "session_id": generationUnit.session_id as Any? ?? NSNull()]).write(to: generationIdentity)
            generationStore.frames[target.host] = HostStatus(id: target.host, reachable: true, units: [generationUnit])
            generationStore.openTerminal(target.host, target.target)
            await generationStore.chat.open(target, store: generationStore)
            try await until("Fresh generation has no transcript and owns one follower", { generationRunner.callsOnDisk().count == 2 && generationStore.chat.awaitingFirstTranscript })
            generationStore.chat.draft = "Generation zero input\n\tKeep spaces  "
            generationStore.chat.send(target, store: generationStore)
            try await until("Generation zero send is suspended", { generationRunner.pending != nil })
            generationRunner.pending?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string("generation-message"), "operation_id": .string("generation-operation")]))); generationRunner.pending = nil
            try await until("Generation zero acceptance settles", { !generationStore.chat.sending })
            let generationInputID = generationStore.chat.inputs.last!.id
            generationStore.chat.draft = "Next generation draft\t  "
            generationStore.chat.draftAttachments = [nextFile]
            let beforeBinding = generationStore.chat.projectionIdentity(target, store: generationStore)
            generationUnit.session_id = generationRunner.session
            generationUnit.queue = MessageQueue(revision: 1, messages: [QueuedMessage(id: "generation-message", text: "Generation zero input\n\tKeep spaces  ", status: "pending", operation: "generation-operation", conversation_revision: 0)])
            generationStore.apply(.host(id: target.host, status: HostStatus(id: target.host, reachable: true, units: [generationUnit]), ts: nil))
            await generationStore.chat.open(target, store: generationStore, restarting: false)
            check(generationRunner.callsOnDisk().count == 2 && generationStore.chat.inputs.last?.id == generationInputID && generationStore.chat.projectionIdentity(target, store: generationStore) == beforeBinding && generationStore.chat.draft == "Next generation draft\t  ", "First native ID leaves revision, follower, accepted identity and next edits stable")
            let generationPage: [String: Any] = ["unit_id": generationRunner.unitID, "launch_id": generationRunner.launchID, "conversation_revision": 0, "session_id": generationRunner.session, "events": [["id": "generation-reply", "kind": "assistant", "text": "Original reply"]]]
            let generationBytes = try JSONSerialization.data(withJSONObject: generationPage)
            try generationBytes.write(to: generationRunner.transcript)
            try await until("Generation zero binds real history", { generationStore.chat.history.items.contains { $0.id == "generation-reply" } })
            let heldGenerationPage = Task { await generationStore.chat.latest(target, store: generationStore) }
            try await until("Generation page is held across authenticated clear", { generationRunner.transcriptPending != nil })
            generationStore.chat.send(target, store: generationStore)
            try await until("Original generation send response remains suspended", { generationRunner.pending != nil })
            generationStore.chat.draft = "Keep the next draft\n\t  "
            generationStore.chat.draftAttachments = [nextFile]
            generationUnit.conversation_revision = 1; generationUnit.session_id = "cleared-" + runtime
            generationStore.apply(.host(id: target.host, status: HostStatus(id: target.host, reachable: true, units: [generationUnit]), ts: nil))
            generationRunner.transcriptPending?.resume(returning: .success(try JSONDecoder().decode(JSONValue.self, from: generationBytes))); generationRunner.transcriptPending = nil
            await heldGenerationPage.value
            check(generationStore.chat.history.items.isEmpty && generationStore.chat.draft == "Keep the next draft\n\t  " && generationStore.chat.draftAttachments == [nextFile], "Authenticated clear invalidates old page and history synchronously while retaining next edits")
            var generationUnknown = Envelope.local("operation_outcome_unknown", "Original acceptance response was lost")
            generationUnknown.error?.details = .object(["operation_id": .string("generation-unknown")])
            generationRunner.pending?.resume(returning: generationUnknown); generationRunner.pending = nil
            try await until("Old-generation unknown completion settles", { !generationStore.chat.sending })
            check(generationStore.chat.inputs.count == 2 && generationStore.chat.inputs.first?.id == generationInputID && generationStore.chat.inputs.last?.phase == .unknown && generationStore.chat.draft == "Keep the next draft\n\t  ", "Clear preserves original accepted and unknown work without copying text into the composer")
            try await until("Clear terminates old follower before replacement open", { generationRunner.callsOnDisk().allSatisfy { row in guard let pid = row["pid"] as? Int32 else { return false }; return kill(pid, 0) != 0 } })
            generationStore.chat.selectDraft(target, store: generationStore)
            check(generationStore.chat.inputs.allSatisfy { $0.conversationRevision == 0 && $0.unitID == generationRunner.unitID && $0.launchID == generationRunner.launchID } && generationStore.chat.inputLabel(generationStore.chat.inputs.last!).contains("Previous conversation"), "Accepted and unknown records retain one original immutable binding after clear")
            check(generationStore.chat.canSubmit(target, store: generationStore), "Known earlier-revision uncertainty does not block an explicit current-conversation draft")
            for (index, revision) in [UInt64(0), nil, UInt64(2), UInt64(1), UInt64(0)].enumerated() {
                generationUnit.queue?.revision = index + 2
                generationUnit.queue?.messages?[0].status = "delivery_unknown"
                generationUnit.queue?.messages?[0].conversation_revision = revision
                generationStore.apply(.host(id: target.host, status: HostStatus(id: target.host, reachable: true, units: [generationUnit]), ts: nil))
                check(generationStore.chat.canSubmit(target, store: generationStore) == (revision == 0), "Only a known older-revision host unknown row can release current Send admission")
            }
            check(generationRunner.calls.filter { $0.first == "send" }.allSatisfy { args in args[1] == generationRunner.unitID && args.firstIndex(of: "--conversation-revision").map { args[$0 + 1] } == "0" && args.firstIndex(of: "--launch-id").map { args[$0 + 1] } == generationRunner.launchID }, "Every original Send carries the captured unit, launch and revision")
            let currentProjection = generationStore.chat.projectionIdentity(target, store: generationStore)
            var staleGeneration = generationUnit; staleGeneration.conversation_revision = 0; staleGeneration.session_id = generationRunner.session
            generationStore.apply(.host(id: target.host, status: HostStatus(id: target.host, reachable: true, units: [staleGeneration]), ts: nil))
            check(generationStore.unitForDisplay(target)?.conversation_revision == 1 && generationStore.chat.projectionIdentity(target, store: generationStore) == currentProjection, "Late old feed frames cannot roll the selected conversation revision backward")
            generationUnit.queue?.revision = 7
            generationUnit.queue?.messages?[0].status = "delivered"
            generationUnit.queue?.messages?[0].session_id = generationRunner.session
            generationStore.apply(.host(id: target.host, status: HostStatus(id: target.host, reachable: true, units: [generationUnit]), ts: nil))
            let oldSource = generationRunner.directory.appendingPathComponent("old-transcript.json")
            try FileManager.default.moveItem(at: generationRunner.transcript, to: oldSource)
            try JSONSerialization.data(withJSONObject: ["unit_id": generationRunner.unitID, "launch_id": generationRunner.launchID, "conversation_revision": 1, "session_id": generationUnit.session_id as Any? ?? NSNull()]).write(to: generationIdentity)
            await generationStore.chat.open(target, store: generationStore)
            try await until("Cleared conversation reports its absent initial history", { generationStore.chat.unavailable != nil && !generationStore.chat.loading })
            check(generationStore.chat.inputs.first?.phase == .delivered && generationStore.chat.awaitingFirstTranscript, "Previous-generation delivered input and queue rows do not imply established current history")
            generationStore.chat.close()
            try FileManager.default.moveItem(at: oldSource, to: generationRunner.transcript)
            await generationStore.chat.open(target, store: generationStore)
            try await until("Wrong-generation source is refused before native binding", { generationStore.chat.failure?.code == "conversation_changed" })
            check(generationStore.chat.history.items.isEmpty && generationStore.chat.sessionIdentity(target, store: generationStore) == generationUnit.session_id, "Wrong-generation page cannot replace the cleared native identity")
            generationStore.chat.close(); generationStore.chat = ChatSession(draftPreferences: prefs)
            generationStore.chat.selectDraft(target, store: generationStore)
            check(generationStore.chat.inputs.count == 2 && generationStore.chat.inputs.allSatisfy { $0.conversationRevision == 0 } && generationStore.chat.draft == "Keep the next draft\n\t  " && generationStore.chat.sendUncertain, "Relaunch preserves previous-revision uncertainty separately from current draft and native binding")
            let originalUnknown = generationStore.chat.inputs.last!
            check(generationStore.chat.inspectionArguments() == ["operation", "show", "generation-unknown"], "Copyable recovery targets the original operation after clear")
            generationRunner.operation = .object(["id": .string("generation-unknown"), "phase": .string("failed"), "outcome": .string("unknown")])
            generationRunner.queue = generationUnit.queue!
            let generationSends = generationRunner.calls.filter { $0.first == "send" }.count
            await generationStore.chat.inspectInput(originalUnknown, target: target, store: generationStore)
            check(generationStore.chat.inputs.last?.phase == .unknown && generationRunner.calls.filter { $0.first == "send" }.count == generationSends && generationRunner.calls.last == ["queue", "ls", generationRunner.unitID], "Previous-revision inspection uses original operation and immutable unit without input replay")
            generationStore.chat.inputs[1].conversationRevision = nil
            check(!generationStore.chat.canSubmit(target, store: generationStore), "A legacy input with missing revision remains fenced until exact ownership is observed")
            generationRunner.queue = MessageQueue(revision: 10, messages: [QueuedMessage(id: "legacy-generation-message", text: generationStore.chat.inputs[1].text, status: "delivery_unknown", operation: "generation-unknown", conversation_revision: 0)])
            await generationStore.chat.inspectInput(generationStore.chat.inputs[1], target: target, store: generationStore)
            check(generationStore.chat.inputs[1].conversationRevision == 0 && generationStore.chat.inputs[1].phase == .unknown && generationStore.chat.canSubmit(target, store: generationStore) && generationRunner.calls.filter { $0.first == "send" }.count == generationSends, "Exact original-unit queue evidence can recover legacy revision ownership without settling or replaying unknown input")
            let generationStaged = generationRunner.directory.appendingPathComponent("transcript.next")
            var currentPage = generationPage
            currentPage["conversation_revision"] = 1; currentPage["session_id"] = generationUnit.session_id
            currentPage["events"] = [["id": "current-reply", "kind": "assistant", "text": "Current reply"]]
            try JSONSerialization.data(withJSONObject: currentPage).write(to: generationStaged)
            check(rename(generationStaged.path, generationRunner.transcript.path) == 0, "Current generation source remains contained")
            await generationStore.chat.open(target, store: generationStore)
            try await until("Cleared generation binds only its own reply", { generationStore.chat.history.items.contains { $0.id == "current-reply" } })
            let earlierOperations = generationStore.chat.inputs.map(\.operationID)
            generationStore.chat.send(target, store: generationStore)
            try await until("Explicit current-revision input can proceed beside earlier uncertainty", { generationRunner.pending != nil })
            let clearRequest = generationRunner.calls.last!
            check(clearRequest.firstIndex(of: "--conversation-revision").map { clearRequest[$0 + 1] } == "1" && generationStore.chat.inputs.last?.conversationRevision == 1, "Current input captures the new revision without rewriting older input ownership")
            generationRunner.pending?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string("new-generation-message"), "operation_id": .string("new-generation-operation")]))); generationRunner.pending = nil
            try await until("Current-revision acceptance settles independently", { !generationStore.chat.sending })
            check(Array(generationStore.chat.inputs.prefix(2).map(\.operationID)) == earlierOperations && generationStore.chat.inputs[1].phase == .unknown && generationStore.chat.inputs.last?.phase == .queued, "Explicit new input never resolves or replays original uncertainty")
            generationStore.chat.draft = "Keep the next draft\n\t  "; generationStore.chat.draftAttachments = [nextFile]
            let heldFull = Task { await generationStore.chat.full(TranscriptEvent(id: "current-reply"), target: target, store: generationStore) }
            try await until("Expanded event read captures current ownership", { generationRunner.transcriptPending != nil })
            generationRunner.transcriptPending?.resume(returning: .success(.object(["id": .string("future-detail"), "kind": .string("assistant"), "text": .string("Wrong generation"), "unit_id": .string(generationRunner.unitID), "launch_id": .string(generationRunner.launchID), "conversation_revision": .number(2), "session_id": .string("later-clear-" + runtime)]))); generationRunner.transcriptPending = nil
            await heldFull.value
            check(generationStore.chat.history.items.isEmpty && generationStore.chat.failure?.code == "conversation_changed", "Expanded event ownership is checked before rendering")
            await generationStore.chat.open(target, store: generationStore)
            try await until("Current source reopens after rejected expansion", { generationStore.chat.history.items.contains { $0.id == "current-reply" } })
            currentPage["conversation_revision"] = 2; currentPage["session_id"] = "later-clear-" + runtime
            currentPage["events"] = [["id": "future-reply", "kind": "assistant", "text": "Future reply"]]
            try JSONSerialization.data(withJSONObject: currentPage).write(to: generationStaged)
            check(rename(generationStaged.path, generationRunner.transcript.path) == 0, "Later native clear remains contained")
            try await until("Stream reset ahead of the feed cannot acquire a new generation", { generationStore.chat.failure?.code == "conversation_changed" })
            check(generationStore.chat.history.items.isEmpty && generationStore.unitForDisplay(target)?.conversation_revision == 1 && generationStore.chat.inputs[1].conversationRevision == 0 && generationStore.chat.inputs[1].phase == .unknown && generationStore.chat.draft == "Keep the next draft\n\t  ", "Reset ownership preserves selected revision, original uncertainty and next text until authoritative feed")
            generationStore.shutdown()
            try await until("Generation tests release all owned children", { generationRunner.callsOnDisk().allSatisfy { row in guard let pid = row["pid"] as? Int32 else { return false }; return kill(pid, 0) != 0 } })
            let refusalRunner = ConversationRunner(path: fixture, root: root, runtime: runtime)
            refusalRunner.namespace = "refusal-"
            let refusalStore = AirshipStore(env: [:], runner: refusalRunner, preferences: prefs)
            refusalStore.chat = ChatSession(draftPreferences: prefs)
            var refusalUnit = Unit(name: refusalRunner.name, role: "orchestrator", runtime: runtime, activity: "idle", unit_id: refusalRunner.unitID, launch_id: refusalRunner.launchID, conversation_revision: 0)
            refusalStore.frames[target.host] = HostStatus(id: target.host, reachable: true, units: [refusalUnit])
            refusalStore.openTerminal(target.host, target.target)
            refusalStore.chat.keepFirstDraft("Original first draft\t  ", target: target, store: refusalStore, unit: refusalUnit)
            let originalRefusal = refusalUnit
            let refusedFirst = Task { await refusalStore.chat.sendFirst(target, text: "Original first draft\t  ", store: refusalStore, unit: originalRefusal) }
            try await until("First Send captures its generation before awaiting acceptance", { refusalRunner.pending != nil })
            let refusedID = refusalStore.chat.inputs.last!.id
            refusalUnit.conversation_revision = 1
            refusalStore.apply(.host(id: target.host, status: HostStatus(id: target.host, reachable: true, units: [refusalUnit]), ts: nil))
            refusalStore.chat.selectDraft(target, store: refusalStore)
            refusalRunner.pending?.resume(returning: .local("busy", "Conversation changed before acceptance")); refusalRunner.pending = nil
            await refusedFirst.value
            check(refusalStore.chat.draft.isEmpty && refusalStore.chat.inputs.last?.phase == .notAttempted && refusalStore.chat.inputs.last?.conversationRevision == 0 && refusalStore.chat.inputs.last?.text == "Original first draft\t  ", "Confirmed old-generation refusal preserves exact original input without restoring it into the cleared composer")
            refusalStore.chat.draft = "Explicit current input\n\t  "
            refusalStore.chat.send(target, store: refusalStore)
            try await until("Explicit current input uses the new binding", { refusalRunner.pending != nil })
            let currentRequest = refusalRunner.calls.last!
            check(currentRequest.firstIndex(of: "--conversation-revision").map { currentRequest[$0 + 1] } == "1" && refusalStore.chat.inputs.last?.id != refusedID && refusalStore.chat.inputs.last?.conversationRevision == 1, "Explicit Send after clear gets current revision and a distinct input identity")
            refusalRunner.pending?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string("current-accepted")])))
            refusalRunner.pending = nil
            try await until("Explicit current input acceptance settles", { !refusalStore.chat.sending })
            check(refusalRunner.calls.filter { $0.first == "send" }.count == 2 && refusalStore.chat.inputs.first?.id == refusedID && refusalStore.chat.inputs.last?.phase == .queued, "Clear and failed acceptance never issue an automatic retry")
            refusalStore.shutdown()
            var recoveryStore = AirshipStore(env: [:], runner: runner, preferences: prefs)
            recoveryStore.inventory = [InventoryHost(id: "box-a", local: true), InventoryHost(id: "box-b", local: false)]
            recoveryStore.chat = ChatSession(draftPreferences: prefs)
            let recoverySource = TermTarget(host: "box-a", target: "draft-source-" + runtime, title: "Draft source")
            let recoveryDestination = TermTarget(host: "box-b", target: "draft-destination-" + runtime, title: "Draft destination")
            let sourceUnit = Unit(name: recoverySource.target, role: "orchestrator", runtime: runtime, activity: "idle", session_id: "source-native", unit_id: "draft-source-" + runtime, launch_id: "source-launch", conversation_revision: 4)
            let destinationUnit = Unit(name: recoveryDestination.target, role: "orchestrator", runtime: runtime, activity: "idle", session_id: "destination-native", unit_id: "draft-destination-" + runtime, launch_id: "destination-launch", conversation_revision: 0)
            recoveryStore.frames[recoverySource.host] = HostStatus(id: recoverySource.host, reachable: true, units: [sourceUnit])
            recoveryStore.frames[recoveryDestination.host] = HostStatus(id: recoveryDestination.host, reachable: true, units: [destinationUnit])
            recoveryStore.openTerminal(recoverySource.host, recoverySource.target, title: recoverySource.title)
            let recoveryText = "Unsent after moving\n\tKeep trailing spaces  "
            let recoveryFile = DraftAttachment(path: "/synthetic/origin/notes.md", name: "notes.md", size: 17, kind: "file", thumbnail: Data([1, 2]), lineStart: 2, lineEnd: 5)
            let recoveryInput = ConversationInput(text: "Earlier accepted work", command: ["send", sourceUnit.unit_id!], session: sourceUnit.session_id, messageID: "source-message", operationID: "source-operation", queuedAttachments: [ChatAttachment(name: "remote.txt", host_path: "/remote/native/remote.txt", host: "box-a")], unitID: sourceUnit.unit_id, launchID: sourceUnit.launch_id, conversationRevision: 4, phase: .unknown)
            recoveryStore.chat.inputs = [recoveryInput]; recoveryStore.chat.draft = recoveryText; recoveryStore.chat.draftAttachments = [recoveryFile]
            recoveryStore.openTerminal(recoveryDestination.host, recoveryDestination.target)
            recoveryStore.chat.draft = "Destination edit"
            recoveryStore.apply(.host(id: recoverySource.host, status: HostStatus(id: recoverySource.host, reachable: true, units: []), ts: nil))
            recoveryStore.shutdown()
            recoveryStore = AirshipStore(env: [:], runner: runner, preferences: prefs)
            recoveryStore.inventory = [InventoryHost(id: "box-a", local: true), InventoryHost(id: "box-b", local: false)]
            recoveryStore.chat = ChatSession(draftPreferences: prefs)
            recoveryStore.frames[recoveryDestination.host] = HostStatus(id: recoveryDestination.host, reachable: true, units: [destinationUnit])
            recoveryStore.openTerminal(recoveryDestination.host, recoveryDestination.target)
            let recovered = recoveryStore.chat.savedDrafts(store: recoveryStore).first { $0.draft.text == recoveryText }!
            check(Palette.commands(recoveryStore).contains { $0.id == "saved-drafts" } && ShellActions.enabled(.savedDrafts, recoveryStore), "Saved draft recovery remains discoverable after a source disappears")
            let recoverySends = runner.calls.filter { $0.first == "send" }.count
            check(recovered.title == recoverySource.title && recovered.host == recoverySource.host && !recoveryStore.chat.recoverDraft(recovered, store: recoveryStore) && recoveryStore.chat.draft == "Destination edit", "Relaunch exposes background source draft after a remote move without overwriting destination text")
            recoveryStore.chat.draft = ""; recoveryStore.chat.draftAttachments = [nextFile]
            check(!recoveryStore.chat.recoverDraft(recovered, store: recoveryStore) && recoveryStore.chat.draftAttachments == [nextFile], "Attachment-only destination drafts refuse replacement")
            recoveryStore.chat.draftAttachments = []
            check(!recoveryStore.chat.canRecoverDraft(recovered, store: recoveryStore), "Saved Drafts disables cross-host attachment recovery")
            check(!recoveryStore.chat.recoverDraft(recovered, store: recoveryStore) && recoveryStore.chat.draft.isEmpty && recoveryStore.chat.draftAttachments.isEmpty, "Cross-host saved draft recovery cannot retarget attachment paths")
            recoveryStore.chat.send(recoveryDestination, store: recoveryStore)
            check(runner.calls.filter { $0.first == "send" }.count == recoverySends && recoveryStore.chat.inputs.isEmpty, "Refused cross-host recovery cannot submit origin files on the destination host")
            let refusedSaved = ConversationDrafts(defaults: prefs); refusedSaved.configure(durable: true)
            check(refusedSaved.get(recovered.id).text == recoveryText && refusedSaved.get(recovered.id).attachments == [recoveryFile] && refusedSaved.get(recovered.id).inputs?.first?.id == recoveryInput.id, "Cross-host refusal preserves exact source text, file ranges and original uncertainty")
            recoveryStore.frames[recoverySource.host] = HostStatus(id: recoverySource.host, reachable: true, units: [sourceUnit])
            recoveryStore.openTerminal(recoverySource.host, recoverySource.target)
            recoveryStore.chat.draft = ""
            recoveryStore.openTerminal(recoveryDestination.host, recoveryDestination.target)
            let attachmentOnly = recoveryStore.chat.savedDrafts(store: recoveryStore).first { $0.id == recovered.id }!
            check(!recoveryStore.chat.recoverDraft(attachmentOnly, store: recoveryStore) && recoveryStore.chat.draftAttachments.isEmpty, "Attachment-only saved drafts refuse cross-host recovery")
            recoveryStore.chat.draftAttachments = [recoveryFile]
            check(!recoveryStore.chat.recoverDraft(attachmentOnly, store: recoveryStore) && recoveryStore.chat.draftAttachments == [recoveryFile], "Identical paths on different hosts never imply shared attachment ownership")
            recoveryStore.chat.draftAttachments = []
            recoveryStore.openTerminal(recoverySource.host, recoverySource.target)
            check(recoveryStore.chat.draft.isEmpty && recoveryStore.chat.draftAttachments == [recoveryFile] && recoveryStore.chat.inputs.first?.id == recoveryInput.id, "Attachment-only origin survives cross-host attempts and reopen")
            recoveryStore.chat.draft = recoveryText
            let recoveryPeer = TermTarget(host: recoverySource.host, target: recoveryDestination.target, title: recoveryDestination.title)
            recoveryStore.frames[recoverySource.host]?.units = [sourceUnit, destinationUnit]
            recoveryStore.openTerminal(recoveryPeer.host, recoveryPeer.target)
            check(!recoveryStore.chat.recoverDraft(attachmentOnly, store: recoveryStore), "A stale attachment-only sheet cannot consume newly edited source text")
            check(recoveryStore.chat.recoverDraft(recovered, store: recoveryStore) && recoveryStore.chat.draft == recoveryText && recoveryStore.chat.draftAttachments == [recoveryFile], "Explicit recovery moves exact unsent text and local file descriptors into an empty composer")
            check(recoveryStore.chat.inputs.isEmpty && recoveryStore.chat.sessionIdentity(recoveryPeer, store: recoveryStore) == destinationUnit.session_id && runner.calls.filter { $0.first == "send" }.count == recoverySends, "Draft recovery neither sends input nor transfers native history or operation ownership")
            let recoverySaved = ConversationDrafts(defaults: prefs); recoverySaved.configure(durable: true)
            let sourceSaved = recoverySaved.get(recoverySource.host + "|unit:" + sourceUnit.unit_id!)
            let destinationSaved = recoverySaved.get(recoveryPeer.host + "|unit:" + destinationUnit.unit_id!)
            check(sourceSaved.text.isEmpty && (sourceSaved.attachments ?? []).isEmpty && sourceSaved.inputs?.first?.id == recoveryInput.id && sourceSaved.inputs?.first?.queuedAttachments == recoveryInput.queuedAttachments && sourceSaved.binding?.revision == 4, "Source accepted input and remote attachment receipts stay in their original binding")
            check(destinationSaved.attachments == [recoveryFile] && destinationSaved.inputs?.isEmpty != false && destinationSaved.binding?.unitID == destinationUnit.unit_id && destinationSaved.binding?.revision == 0, "Destination retains local attachment origin and its own conversation binding")
            recoveryStore.closeTerminal()
            check(recoveryStore.chat.savedDrafts(store: recoveryStore).contains { $0.draft.text == recoveryText }, "Closing the current conversation leaves its draft accessible without a mounted unit")
            recoveryStore.openTerminal(recoveryPeer.host, recoveryPeer.target)
            recoveryStore.chat.send(recoveryPeer, store: recoveryStore)
            try await until("Same-host recovered draft reaches explicit Send", { runner.pending != nil })
            let recoveredSend = runner.calls.last!
            check(runner.callHosts.last == recoverySource.host && recoveredSend[1] == destinationUnit.unit_id && recoveredSend.contains("/synthetic/origin/notes.md:2:5") && recoveryStore.chat.inputs.last?.text == recoveryText && recoveryStore.chat.inputs.last?.attachments == [recoveryFile], "Recovered Send preserves exact text and attachment origin on the original host")
            recoveryStore.chat.draft = "Next edit after recovery\n\t  "
            runner.pending?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string("recovered-message"), "operation_id": .string("recovered-operation")]))); runner.pending = nil
            try await until("Recovered Send acceptance settles independently", { !recoveryStore.chat.sending })
            check(recoveryStore.chat.draft == "Next edit after recovery\n\t  " && recoveryStore.chat.inputs.last?.phase == .queued, "Recovered Send keeps the next edit separate from accepted input")
            recoveryStore.shutdown()
            let messageRunner = ConversationRunner(path: fixture, root: root, runtime: runtime)
            messageRunner.namespace = "message-sheet-"
            let messageUnit = Unit(name: messageRunner.name, role: "orchestrator", runtime: runtime, activity: "idle", unit_id: messageRunner.unitID, launch_id: messageRunner.launchID, conversation_revision: 3)
            let messageTarget = TermTarget(host: "box-a", target: messageUnit.displayName, title: messageUnit.displayName)
            var messageReplacement = messageUnit
            messageReplacement.unit_id = "message-replacement-" + runtime; messageReplacement.launch_id = "replacement-launch"
            let messageDrafts = ConversationDrafts(defaults: prefs); messageDrafts.configure(durable: true)
            let messageScope = "box-a|unit:" + messageUnit.unit_id!
            let messageReplacementScope = "box-a|unit:" + messageReplacement.unit_id!
            messageDrafts.put(.init(text: "Replacement next text", attachments: [nextFile]), key: messageReplacementScope)
            let messageStore = AirshipStore(env: [:], runner: messageRunner, preferences: prefs)
            messageStore.chat = ChatSession(draftPreferences: prefs)
            messageStore.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [messageUnit])
            messageStore.openTerminal(messageTarget.host, messageTarget.target)
            let sheetText = "  Ordinary sheet text\n\tKeep spacing  "
            messageStore.chat.draft = sheetText
            let message = UnitMessageDraft(host: messageTarget.host, unit: messageUnit)
            message.load(store: messageStore); message.text = sheetText
            let sheetSend = Task { await message.send(store: messageStore) }
            try await until("Message sheet reaches suspended submission", { messageRunner.pending != nil })
            let sheetRequest = messageRunner.calls.last!
            check(sheetRequest[1] == messageUnit.unit_id && sheetRequest.firstIndex(of: "--launch-id").map { sheetRequest[$0 + 1] } == messageUnit.launch_id && sheetRequest.firstIndex(of: "--conversation-revision").map { sheetRequest[$0 + 1] } == "3" && sheetRequest.contains("--queue"), "Message sheet captures immutable unit, launch and revision instead of a reusable display name")
            check(messageStore.chat.draft == sheetText && messageStore.chat.inputs.last?.phase == .submitting && messageStore.chat.inputs.last?.restoresDraft == false && message.busy && message.receipt?.phase == .submitting, "Message sheet records a local submission without consuming an equal independent composer draft or claiming acceptance")
            messageDrafts.configure(durable: false); messageDrafts.configure(durable: true)
            check(message.text.isEmpty && messageDrafts.get(messageScope + "|message").text.isEmpty && messageDrafts.get(messageScope).inputs?.last?.text == sheetText, "Sheet submission atomically consumes its own durable draft and records the original input")
            messageStore.chat.draft = "Independent composer edit"; messageStore.chat.draftAttachments = [nextFile]
            message.text = "Next sheet edit\n  "
            messageStore.apply(.host(id: messageTarget.host, status: HostStatus(id: messageTarget.host, reachable: true, units: [messageReplacement]), ts: nil))
            messageStore.openTerminal(messageTarget.host, messageTarget.target)
            var sheetUnknown = Envelope.local("not_submitted", "Native receipt is unknown", hint: "Inspect the original operation")
            sheetUnknown.error?.details = .object(["operation_id": .string("sheet-operation-" + runtime)])
            messageRunner.pending?.resume(returning: sheetUnknown); messageRunner.pending = nil
            await sheetSend.value
            check(message.receipt?.phase == .unknown && message.receipt?.text == sheetText && message.text == "Next sheet edit\n  " && !message.canSubmit && !message.busy, "Unknown sheet input retains exact text, independent next edits and a replay fence")
            check(messageStore.chat.draft == "Replacement next text" && messageStore.chat.draftAttachments == [nextFile] && messageStore.chat.inputs.isEmpty, "Late sheet outcome never changes a same-name replacement draft")
            messageDrafts.configure(durable: false); messageDrafts.configure(durable: true)
            let originalMessageDraft = messageDrafts.get(messageScope)
            check(originalMessageDraft.text == "Independent composer edit" && originalMessageDraft.attachments == [nextFile] && originalMessageDraft.inputs?.last?.operationID == "sheet-operation-" + runtime && originalMessageDraft.inputs?.last?.conversationRevision == 3, "Original sheet receipt and separate composer work remain in the original immutable scope")
            let reopenedMessage = UnitMessageDraft(host: messageTarget.host, unit: messageUnit)
            reopenedMessage.load(store: messageStore)
            check(reopenedMessage.text == "Next sheet edit\n  ", "Sheet next draft survives closing and reopening independently of the original submitted text")
            reopenedMessage.text = "Another edit"
            check(reopenedMessage.receipt?.id == message.receipt?.id && !reopenedMessage.canSubmit && reopenedMessage.inspectArguments == ["operation", "show", "sheet-operation-" + runtime], "Reopening a message sheet restores original uncertainty and exact inspection ownership")
            await reopenedMessage.send(store: messageStore)
            check(messageRunner.calls.filter { $0.first == "send" }.count == 1, "Reopened sheet uncertainty cannot replay input")
            messageRunner.operation = .object(["id": .string("sheet-operation-" + runtime), "phase": .string("succeeded"), "outcome": .string("confirmed"), "result": .object(["result": .string("sent"), "message_id": .string("sheet-message")])])
            messageRunner.queue = MessageQueue(revision: 4, messages: [QueuedMessage(id: "sheet-message", text: sheetText, status: "delivered", session_id: "sheet-native", operation: "sheet-operation-" + runtime, conversation_revision: 3)])
            await reopenedMessage.inspect(store: messageStore)
            check(reopenedMessage.receipt?.phase == .delivered && reopenedMessage.text == "Another edit" && messageRunner.calls.contains(["queue", "ls", messageUnit.unit_id!]) && messageStore.chat.inputs.isEmpty, "Sheet inspection reconciles the original receipt without binding history or inputs to the replacement")
            await reopenedMessage.send(store: messageStore)
            check(messageRunner.calls.filter { $0.first == "send" }.count == 1 && reopenedMessage.failure?.code == "not_ready" && reopenedMessage.text == "Another edit", "An old sheet cannot submit into a known replacement after inspection")
            let legacyMessageUnit = Unit(name: "legacy-message-" + runtime, role: "orchestrator", runtime: runtime, activity: "idle")
            messageStore.apply(.host(id: messageTarget.host, status: HostStatus(id: messageTarget.host, reachable: true, units: [messageReplacement, legacyMessageUnit]), ts: nil))
            let legacyMessage = UnitMessageDraft(host: messageTarget.host, unit: legacyMessageUnit)
            legacyMessage.load(store: messageStore); legacyMessage.text = "Legacy ordinary text\t  "
            let legacySend = Task { await legacyMessage.send(store: messageStore) }
            try await until("Optional-field message sheet reaches submission", { messageRunner.pending != nil })
            let legacyRequest = messageRunner.calls.last!
            check(legacyRequest[1] == legacyMessageUnit.displayName && !legacyRequest.contains("--launch-id") && !legacyRequest.contains("--conversation-revision"), "Legacy sheet compatibility never invents optional ownership flags")
            messageRunner.pending?.resume(returning: .local("not_ready", "Input was not attempted")); messageRunner.pending = nil
            await legacySend.value
            let refusedMessageID = legacyMessage.receipt!.id
            check(legacyMessage.receipt?.phase == .notAttempted && legacyMessage.receipt?.label == "Not sent" && legacyMessage.text == "Legacy ordinary text\t  " && legacyMessage.canSubmit && messageStore.chat.draft == "Replacement next text", "Confirmed sheet refusal preserves editable text without restoring it into an unrelated composer")
            var lateMessageUnit = legacyMessageUnit; lateMessageUnit.session_id = "late-message-native"
            messageStore.apply(.host(id: messageTarget.host, status: HostStatus(id: messageTarget.host, reachable: true, units: [messageReplacement, lateMessageUnit]), ts: nil))
            let retryMessage = Task { await legacyMessage.send(store: messageStore) }
            try await until("Explicit confirmed-not-attempted sheet retry reaches submission", { messageRunner.pending != nil })
            messageRunner.pending?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string("legacy-sheet-message"), "operation_id": .string("legacy-sheet-operation")]))); messageRunner.pending = nil
            await retryMessage.value
            check(legacyMessage.receipt?.id == refusedMessageID && legacyMessage.receipt?.phase == .queued && legacyMessage.text.isEmpty && legacyMessage.receipt?.operationID == "legacy-sheet-operation", "Explicit unaccepted sheet retry retains local identity and late native binding while awaiting real delivery")
            check(messageStore.chat.draft == "Replacement next text" && messageStore.chat.draftAttachments == [nextFile] && messageStore.chat.inputs.isEmpty, "Every sheet outcome preserves the mounted replacement composer and attachments")
            let oldSheet = UnitMessageDraft(host: messageTarget.host, unit: legacyMessageUnit)
            oldSheet.load(store: messageStore); oldSheet.text = "Original pending sheet action"
            let newSheet = UnitMessageDraft(host: messageTarget.host, unit: legacyMessageUnit)
            newSheet.load(store: messageStore); newSheet.text = "Newly reopened sheet edit\t  "
            let oldSheetSend = Task { await oldSheet.send(store: messageStore) }
            try await until("Previously dispatched sheet action reaches admission after reopening", { messageRunner.pending != nil })
            check(messageStore.chat.messageDraft(oldSheet.target, unit: legacyMessageUnit, store: messageStore) == "Newly reopened sheet edit\t  ", "Older sheet admission cannot consume or overwrite a newer sheet draft")
            messageRunner.pending?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string("old-sheet-message"), "operation_id": .string("old-sheet-operation")]))); messageRunner.pending = nil
            await oldSheetSend.value
            check(newSheet.text == "Newly reopened sheet edit\t  " && messageStore.chat.messageDraft(newSheet.target, unit: legacyMessageUnit, store: messageStore) == newSheet.text, "Older sheet completion preserves newer persisted edits")
            messageStore.shutdown()
            let restoredMessageStore = AirshipStore(env: [:], runner: messageRunner, preferences: prefs)
            restoredMessageStore.chat = ChatSession(draftPreferences: prefs)
            restoredMessageStore.frames[messageTarget.host] = HostStatus(id: messageTarget.host, reachable: true, units: [messageReplacement])
            restoredMessageStore.openTerminal(messageTarget.host, messageTarget.target)
            let restoredMessage = UnitMessageDraft(host: messageTarget.host, unit: messageUnit)
            restoredMessage.load(store: restoredMessageStore)
            check(restoredMessage.text == "Another edit" && restoredMessageStore.chat.draft == "Replacement next text" && restoredMessageStore.chat.savedDrafts(store: restoredMessageStore).contains { $0.title == "Message to " + messageUnit.displayName && $0.draft.text == "Another edit" }, "Relaunch preserves the separate message draft and exposes it for explicit recovery without changing the replacement composer")
            restoredMessageStore.shutdown()
            let staleStore = AirshipStore(env: [:], runner: messageRunner, preferences: prefs, feedsEnabled: true)
            staleStore.chat = ChatSession(draftPreferences: prefs)
            staleStore.frames[messageTarget.host] = HostStatus(id: messageTarget.host, reachable: true, units: [messageReplacement])
            staleStore.connection = .connected; staleStore.feedUp = true
            staleStore.lastSeen[messageTarget.host] = Date()
            let offlineMessage = UnitMessageDraft(host: messageTarget.host, unit: messageReplacement)
            offlineMessage.load(store: staleStore); offlineMessage.text = "Preserve offline sheet text\t  "
            let beforeOffline = messageRunner.calls.count
            for unreachable in [true, false] {
                staleStore.frames[messageTarget.host]?.reachable = !unreachable
                staleStore.lastSeen[messageTarget.host] = unreachable ? Date() : .distantPast
                check(!staleStore.canMutate(messageTarget.host) && staleStore.chat.beginMessage(messageTarget, text: offlineMessage.text, unit: messageReplacement, store: staleStore) == nil, "Unreachable or stale host cannot admit a message-sheet write")
                await offlineMessage.send(store: staleStore)
                check(messageRunner.calls.count == beforeOffline && offlineMessage.text == "Preserve offline sheet text\t  " && offlineMessage.receipt == nil && staleStore.chat.messageDraft(messageTarget, unit: messageReplacement, store: staleStore) == offlineMessage.text, "Host refusal preserves exact separate sheet draft and issues zero CLI calls")
            }
            staleStore.shutdown()
            let revisionMessageRunner = ConversationRunner(path: fixture, root: root, runtime: runtime)
            revisionMessageRunner.namespace = "revision-message-"
            let revisionMessageStore = AirshipStore(env: [:], runner: revisionMessageRunner, preferences: prefs)
            revisionMessageStore.chat = ChatSession(draftPreferences: prefs)
            var revisionMessageUnit = Unit(name: revisionMessageRunner.name, role: "orchestrator", runtime: runtime, activity: "idle", queue: MessageQueue(revision: 1, messages: [QueuedMessage(id: "old-sheet-message", text: "Original uncertain sheet message", status: "delivery_unknown", operation: "old-sheet-operation", conversation_revision: 0)]), unit_id: revisionMessageRunner.unitID, launch_id: revisionMessageRunner.launchID, conversation_revision: 1)
            revisionMessageStore.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [revisionMessageUnit])
            revisionMessageStore.openTerminal("box-a", revisionMessageUnit.displayName)
            let revisionMessageTarget = revisionMessageStore.terminal!
            let oldSheetInput = ConversationInput(text: "Original uncertain sheet message", command: ["send", revisionMessageRunner.unitID], operationID: "old-sheet-operation", unitID: revisionMessageRunner.unitID, launchID: revisionMessageRunner.launchID, conversationRevision: 0, phase: .unknown)
            revisionMessageStore.chat.inputs = [oldSheetInput]
            let newRevisionMessage = UnitMessageDraft(host: "box-a", unit: revisionMessageUnit)
            newRevisionMessage.load(store: revisionMessageStore); newRevisionMessage.text = "  Independent message after clear\nwith ordinary text.  "
            check(newRevisionMessage.canSubmit && newRevisionMessage.receipt?.id == oldSheetInput.id && newRevisionMessage.receiptLabel?.contains("Previous conversation") == true, "Message sheet permits explicit new-revision input while retaining older uncertainty for inspection")
            check(newRevisionMessage.inspectArguments == ["operation", "show", "old-sheet-operation"], "Older sheet uncertainty keeps its exact original operation")
            for revision in [UInt64?.none, UInt64(1), UInt64(2)] {
                revisionMessageStore.chat.inputs[0].conversationRevision = revision
                let ambiguousSheet = UnitMessageDraft(host: "box-a", unit: revisionMessageUnit)
                ambiguousSheet.load(store: revisionMessageStore)
                check(!ambiguousSheet.canSubmit && revisionMessageStore.chat.beginMessage(revisionMessageTarget, text: "Do not admit ambiguous input", unit: revisionMessageUnit, store: revisionMessageStore) == nil && revisionMessageRunner.calls.isEmpty, "Current future and missing local revisions fence every message writer")
            }
            revisionMessageStore.chat.inputs = [oldSheetInput]
            var currentSheetInput = oldSheetInput
            currentSheetInput.id = UUID().uuidString; currentSheetInput.conversationRevision = 1; currentSheetInput.operationID = "current-sheet-operation"
            revisionMessageStore.chat.inputs = [currentSheetInput, oldSheetInput]
            let currentBlockedSheet = UnitMessageDraft(host: "box-a", unit: revisionMessageUnit)
            currentBlockedSheet.load(store: revisionMessageStore)
            check(!currentBlockedSheet.canSubmit && currentBlockedSheet.receipt?.id == currentSheetInput.id, "Current uncertainty takes inspection priority over a later stored old-generation receipt")
            revisionMessageStore.chat.inputs = [oldSheetInput]
            for revision in [UInt64?.none, UInt64(1), UInt64(2)] {
                revisionMessageUnit.queue?.messages?[0].conversation_revision = revision
                revisionMessageStore.frames["box-a"]?.units = [revisionMessageUnit]
                check(revisionMessageStore.chat.beginMessage(revisionMessageTarget, text: "Do not admit ambiguous queue input", unit: revisionMessageUnit, store: revisionMessageStore) == nil && revisionMessageRunner.calls.isEmpty, "Current future and missing host queue revisions fence the message sheet")
            }
            revisionMessageUnit.queue?.messages?[0].conversation_revision = 0
            revisionMessageStore.frames["box-a"]?.units = [revisionMessageUnit]
            let explicitRevisionText = newRevisionMessage.text
            let revisionSheetSend = Task { await newRevisionMessage.send(store: revisionMessageStore) }
            try await until("Explicit new-revision sheet input reaches durable admission", { revisionMessageRunner.pending != nil })
            let revisionSheetArgs = revisionMessageRunner.calls.last!
            check(revisionSheetArgs[1] == revisionMessageRunner.unitID && revisionSheetArgs.contains(explicitRevisionText) && revisionSheetArgs.firstIndex(of: "--conversation-revision").map { revisionSheetArgs[$0 + 1] } == "1", "Message sheet captures current immutable binding and exact independent text")
            newRevisionMessage.text = "Next sheet edit remains independent"
            revisionMessageRunner.pending?.resume(returning: .success(.object(["result": .string("queued"), "message_id": .string("new-sheet-message"), "operation_id": .string("new-sheet-operation")]))); revisionMessageRunner.pending = nil
            await revisionSheetSend.value
            check(revisionMessageStore.chat.inputs.first?.phase == .unknown && revisionMessageStore.chat.inputs.first?.operationID == "old-sheet-operation" && newRevisionMessage.receipt?.conversationRevision == 1 && newRevisionMessage.receipt?.phase == .queued && newRevisionMessage.text == "Next sheet edit remains independent", "New-revision sheet acceptance never settles replays or restores original uncertainty")
            revisionMessageStore.shutdown()

            for (index, replacementFiles) in [[], [nextFile]].enumerated() {
                let recoveredRunner = ConversationRunner(path: fixture, root: root, runtime: runtime)
                recoveredRunner.namespace = "recovered-start-\(index)-"; recoveredRunner.holdStart = true; recoveredRunner.holdOperation = true
                let recoveredStore = AirshipStore(env: [:], runner: recoveredRunner, preferences: prefs)
                recoveredStore.chat = ChatSession(draftPreferences: prefs)
                recoveredStore.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [])
                recoveredStore.beginNew(host: "box-a", folder: "/workspace/project")
                let recoveredLaunch = recoveredStore.pendingSession!
                let recoveredText = "  Recover original start\nwithout sending it.  "
                recoveredLaunch.text = recoveredText
                await recoveredLaunch.resolution?.value
                let lostStart = Task { await recoveredStore.launchDraft(recoveredLaunch) }
                try await until("Original start response can be lost before recovery", { recoveredRunner.startPending != nil })
                var startUnknown = Envelope.local("operation_outcome_unknown", "Inspect the original start")
                startUnknown.error?.details = .object(["operation_id": .string("recovered-start-operation")])
                recoveredRunner.startPending?.resume(returning: startUnknown); recoveredRunner.startPending = nil
                await lostStart.value
                check(recoveredLaunch.startUncertain && recoveredRunner.calls.filter { $0.first == "send" }.isEmpty, "Lost start has an inspectable original operation and no first Send")
                let recoveredReplacement = Unit(name: recoveredRunner.name, role: "orchestrator", runtime: runtime, activity: "idle", unit_id: "recovered-replacement-\(index)-" + runtime, launch_id: "replacement-launch", conversation_revision: 0)
                recoveredStore.frames["box-a"]?.units = [recoveredReplacement]
                recoveredStore.openTerminal("box-a", recoveredReplacement.displayName)
                let recoveredTarget = recoveredStore.terminal!
                let replacementInput = ConversationInput(text: "Replacement uncertainty", command: ["send", recoveredReplacement.unit_id!], operationID: "replacement-operation", unitID: recoveredReplacement.unit_id, launchID: recoveredReplacement.launch_id, conversationRevision: 0, phase: .unknown)
                recoveredStore.chat.draft = ""; recoveredStore.chat.draftAttachments = replacementFiles; recoveredStore.chat.inputs = [replacementInput]
                let inspectingStart = Task { await recoveredStore.inspectStart(recoveredLaunch) }
                try await until("Original operation inspection is suspended after replacement selection", { recoveredRunner.operationPending != nil })
                let recoveredOriginal = Unit(name: recoveredRunner.name, host: "box-a", role: "orchestrator", runtime: runtime, activity: "idle", unit_id: recoveredRunner.unitID, launch_id: recoveredRunner.launchID, conversation_revision: 0)
                let recoveredData = try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(recoveredOriginal))
                recoveredRunner.operationPending?.resume(returning: .success(.object(["operation": .object(["id": .string("recovered-start-operation"), "command": .string("start"), "phase": .string("succeeded"), "result": .object(["unit": recoveredData])])]))); recoveredRunner.operationPending = nil
                await inspectingStart.value
                check(recoveredStore.chat.draft.isEmpty && recoveredStore.chat.draftAttachments == replacementFiles && recoveredStore.chat.inputs.first?.id == replacementInput.id && recoveredStore.unitForDisplay(recoveredTarget)?.unit_id == recoveredReplacement.unit_id, "Recovered Start cannot seed its original text into an empty same-name replacement composer")
                let recoveredDrafts = ConversationDrafts(defaults: prefs); recoveredDrafts.configure(durable: true)
                check(recoveredDrafts.get("box-a|unit:" + recoveredRunner.unitID).text == recoveredText && recoveredLaunch.launchedUnit?.unit_id == recoveredRunner.unitID && recoveredRunner.calls.filter { $0.first == "send" }.isEmpty, "Recovered start retains original draft and metadata without automatic input")
                recoveredStore.openTerminal("box-a", recoveredOriginal.displayName, unit: recoveredOriginal)
                check(recoveredStore.chat.draft == recoveredText && recoveredStore.sessions[recoveredTarget.id] === recoveredLaunch, "Explicit original reopen recovers inspected start text in its own session")
                recoveredStore.shutdown()
            }

            for detailPhase in ["show", "peek", "clear", "launch", "late-id", "feed", "offline", "unreachable", "feed-down", "hidden", "terminal", "shutdown", "wrong", "legacy"] {
                let detailRunner = ConversationRunner(path: fixture, root: root, runtime: runtime)
                let detailStore = AirshipStore(env: [:], runner: detailRunner, preferences: prefs)
                detailStore.chat = ChatSession(draftPreferences: prefs)
                let detailOwner = Unit(name: "same-lane", role: "lane", kind: "command", runtime: runtime, activity: "done", unit_id: "detail-" + detailPhase + "-" + runtime, launch_id: "original-launch", conversation_revision: 0)
                let detailTarget = TermTarget(host: "box-a", target: detailOwner.displayName, title: detailOwner.displayName)
                detailStore.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [detailOwner])
                detailStore.openTerminal(detailTarget.host, detailTarget.target)
                detailStore.chat.draft = "Original programmatic draft"
                var detailFinished = false
                let reading = Task { await detailStore.laneDetails.open(detailTarget, unit: detailOwner, store: detailStore); detailFinished = true }
                try await until("Programmatic original show is suspended", { detailRunner.showPending != nil })
                let ownerData = try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(detailOwner))
                let originalDetails: JSONValue = .object(["unit": ownerData, "spec": .object(["argv": .array([.string("original-command")])])])
                if detailPhase == "peek" {
                    detailRunner.showPending?.resume(returning: .success(originalDetails)); detailRunner.showPending = nil
                    try await until("Programmatic original peek is suspended", { detailRunner.peekPending != nil })
                }
                let oldDetailIdentity = detailStore.laneDetails.identity(detailTarget, unit: detailOwner)
                var nextDetailOwner = detailOwner
                switch detailPhase {
                case "show", "peek", "feed": nextDetailOwner.unit_id = "replacement-" + detailOwner.unit_id!; nextDetailOwner.launch_id = "replacement-launch"
                case "clear": nextDetailOwner.conversation_revision = 1
                case "launch": nextDetailOwner.launch_id = "new-launch"
                case "late-id": nextDetailOwner.session_id = "late-authentic-session"
                default: break
                }
                if detailPhase == "offline" { detailStore.apply(.hostError(id: "box-a", error: BriefError(code: "offline", message: "Synthetic read interruption", reachable: false), ts: nil)) }
                else if detailPhase == "shutdown" { detailStore.shutdown() }
                else if detailPhase == "unreachable" { detailStore.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: false, units: [detailOwner]), ts: nil)) }
                else if detailPhase == "feed-down" { detailStore.feedState(false) }
                else if detailPhase == "hidden" { detailStore.visibility(false) }
                else if detailPhase == "terminal" { detailStore.terminalModes[detailTarget.id] = true }
                else { detailStore.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [nextDetailOwner]), ts: nil)) }
                if ["show", "peek"].contains(detailPhase) {
                    detailStore.openTerminal(detailTarget.host, detailTarget.target)
                    detailStore.chat.draft = "Replacement programmatic draft"
                }
                let invalidated = ["show", "peek", "clear", "launch", "offline", "unreachable", "feed-down", "hidden", "terminal", "shutdown"].contains(detailPhase)
                if detailPhase == "peek" {
                    detailRunner.peekPending?.resume(returning: .success(.object(["lines": .array([.string("original output")])]))); detailRunner.peekPending = nil
                } else {
                    var response = originalDetails
                    if detailPhase == "wrong" {
                        var wrongOwner = detailOwner; wrongOwner.conversation_revision = 2
                        response = .object(["unit": try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(wrongOwner))])
                    } else if detailPhase == "legacy" { response = .object(["spec": .object(["argv": .array([.string("original-command")])])]) }
                    detailRunner.showPending?.resume(returning: .success(response)); detailRunner.showPending = nil
                }
                if !invalidated && detailPhase != "wrong" {
                    try await until("Same-owner programmatic peek follows its captured show", { detailRunner.peekPending != nil })
                    detailRunner.peekPending?.resume(returning: .success(.object(["lines": .array([.string("original output")])]))); detailRunner.peekPending = nil
                }
                if invalidated {
                    try await until("Interrupted programmatic read finishes or reaches its old tail boundary", { detailFinished || detailRunner.peekPending != nil })
                    detailRunner.peekPending?.resume(returning: .success(.object(["lines": .array([.string("late original output")])]))); detailRunner.peekPending = nil
                }
                await reading.value
                if invalidated {
                    check(detailStore.laneDetails.detail == nil && detailStore.laneDetails.lines.isEmpty, "Held old programmatic reply cannot publish before the replacement view task")
                    check(detailPhase == "peek" ? detailRunner.peekCancelled == 1 : detailRunner.showCancelled == 1, "Selection launch revision disconnection and shutdown cancel the owned programmatic read")
                    if ["show", "peek"].contains(detailPhase) {
                        check(detailStore.chat.draft == "Replacement programmatic draft", "Late lane reads preserve the replacement draft")
                        detailStore.openTerminal(detailTarget.host, detailTarget.target, unit: detailOwner)
                        check(detailStore.chat.draft == "Original programmatic draft", "Reopening the original programmatic owner preserves its saved text")
                    }
                } else if detailPhase == "wrong" {
                    check(detailStore.laneDetails.failure?.code == "conversation_changed" && detailStore.laneDetails.detail == nil && detailRunner.peekPending == nil, "Explicit wrong-generation lane response cannot publish or trigger a tail read")
                } else {
                    check(detailStore.laneDetails.detail?["spec"]?["argv"]?.array?.first?.string == "original-command" && detailStore.laneDetails.lines == ["original output"], "Pinned feed ownership late native IDs and optional response metadata preserve original lane details")
                    check(oldDetailIdentity == detailStore.laneDetails.identity(detailTarget, unit: detailStore.unitForDisplay(detailTarget)), "Late feed replacement and first native ID never churn the mounted lane identity")
                }
                check(detailRunner.calls.first { $0.first == "show" } == ["show", detailOwner.unit_id!], "Programmatic show captures the immutable original selector")
                if detailRunner.calls.contains(where: { $0.first == "peek" }) { check(detailRunner.calls.first { $0.first == "peek" } == ["peek", detailOwner.unit_id!, "--lines", "200"], "Programmatic peek shares the same immutable original selector") }
                detailStore.shutdown()
            }

            let configurationRunner = ConversationRunner(path: fixture, root: root, runtime: runtime)
            configurationRunner.namespace = "configuration-"; configurationRunner.holdActions = true
            let configurationStore = AirshipStore(env: [:], runner: configurationRunner, preferences: prefs)
            configurationStore.chat = ChatSession(draftPreferences: prefs)
            configurationStore.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [])
            configurationStore.beginNew(host: "box-a", folder: "/workspace/project")
            let configurationLaunch = configurationStore.pendingSession!
            let configurationText = "  Unsent original configuration draft\nExact next line.  "
            configurationLaunch.text = configurationText
            await configurationLaunch.resolution?.value
            await configurationStore.launchDraft(configurationLaunch, terminal: true)
            let configurationTarget = configurationLaunch.target!
            let configurationOwner = configurationLaunch.launchedUnit!
            let configurationFile = DraftAttachment(path: "/synthetic/configuration.txt", name: "configuration.txt", size: 10, kind: "file")
            configurationStore.chat.keepAttachment(configurationFile, target: configurationTarget)
            var nextConfiguration = configurationLaunch.state; nextConfiguration.cwd = "/workspace/changed"
            var configurationFinished = false
            let configuring = Task {
                await configurationStore.replaceSession(configurationLaunch, with: nextConfiguration)
                configurationFinished = true
            }
            try await until("Configuration resolves or reaches the old preflight boundary", { configurationFinished || configurationRunner.showPending != nil })
            var activeConfigurationOwner = configurationOwner
            activeConfigurationOwner.queue = MessageQueue(revision: 1, messages: [QueuedMessage(id: "accepted-during-configuration", text: "  Concurrent accepted input  ", status: "pending", conversation_revision: configurationOwner.conversation_revision)])
            configurationStore.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [activeConfigurationOwner]), ts: nil))
            if configurationRunner.showPending != nil {
                var staleUnusedOwner = configurationOwner; staleUnusedOwner.activity = "idle"
                let staleData = try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(staleUnusedOwner))
                configurationRunner.showPending?.resume(returning: .success(.object(["unit": staleData]))); configurationRunner.showPending = nil
                try await until("Old unused preflight completes or attempts Stop", { configurationFinished || configurationRunner.actionPending != nil })
            }
            check(!configurationRunner.calls.contains { $0.first == "stop" } && configurationRunner.calls.filter { $0.first == "start" }.count == 1, "Fresh configuration cannot Stop a launch using a stale unused read after concurrent input acceptance")
            await configuring.value
            check(configurationLaunch.state.cwd == "/workspace/project" && configurationLaunch.retryState?.cwd == nextConfiguration.cwd && configurationLaunch.failure?.code == "session_configuration_locked", "Launched settings stay intact with an explicit recoverable configuration refusal")
            check(configurationStore.unitForDisplay(configurationTarget)?.unit_id == configurationOwner.unit_id && configurationStore.chat.draft == configurationText && configurationStore.chat.draftAttachments == [configurationFile] && configurationStore.unitForDisplay(configurationTarget)?.queue == activeConfigurationOwner.queue, "Configuration refusal preserves the selected original draft attachments and accepted queue")
            configurationStore.newConfigurationDraft(configurationLaunch)
            let localConfiguration = configurationStore.pendingSession!
            await localConfiguration.resolution?.value
            check(localConfiguration !== configurationLaunch && localConfiguration.target == nil && localConfiguration.state.cwd == nextConfiguration.cwd && localConfiguration.text.isEmpty, "Configuration recovery creates only a separate empty local draft with requested settings")
            check(configurationRunner.calls.filter { ["start", "stop", "send"].contains($0.first ?? "") }.count == 1 && configurationLaunch.launchedUnit?.unit_id == configurationOwner.unit_id, "New configuration never stops sends or restarts the original launch")
            localConfiguration.text = "Separate new draft edits"
            configurationLaunch.retryState?.cwd = "/workspace/another-choice"
            configurationStore.newConfigurationDraft(configurationLaunch)
            check(configurationStore.pendingSession === localConfiguration && localConfiguration.state.cwd == nextConfiguration.cwd && localConfiguration.text == "Separate new draft edits", "Delayed configuration recovery cannot retarget a different local draft")
            configurationStore.openTerminal(configurationTarget.host, configurationTarget.target, unit: activeConfigurationOwner)
            check(configurationStore.chat.draft == configurationText && configurationStore.chat.draftAttachments == [configurationFile] && configurationStore.sessions[configurationTarget.id] === configurationLaunch, "Reopening the original preserves its exact draft and launch metadata after local recovery")
            configurationStore.shutdown()

            let resolutionRunner = ConversationRunner(path: fixture, root: root, runtime: runtime)
            resolutionRunner.holdConfig = true
            let resolutionStore = AirshipStore(env: [:], runner: resolutionRunner, preferences: prefs)
            let resolutionOwner = Unit(name: "resolution-replacement", role: "orchestrator", runtime: runtime, activity: "idle", unit_id: "resolution-replacement-" + runtime, launch_id: "resolution-launch")
            resolutionStore.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [resolutionOwner])
            let resolvingLaunch = SessionLaunch(CreateState(kind: "orchestrator", host: "box-a", runtime: runtime, cwd: "/workspace/project"))
            resolvingLaunch.text = "Preserve the interrupted configuration draft"
            resolutionStore.pendingSession = resolvingLaunch
            let resolvingStart = Task { await resolutionStore.startSession(resolvingLaunch, resolve: true) }
            try await until("Direct Start resolver is suspended before effects", { resolutionRunner.configPending != nil })
            resolutionStore.openTerminal("box-a", resolutionOwner.displayName)
            resolutionStore.chat.draft = "Selection during configuration"
            resolutionRunner.configPending?.resume(returning: .success(.object(["config": .object([:])]))); resolutionRunner.configPending = nil
            await resolvingStart.value
            check(resolutionRunner.configCancelled == 1 && !resolutionRunner.calls.contains { $0.first == "start" }, "Selection change cancels direct Start resolution and prevents its late effect")
            check(resolvingLaunch.text == "Preserve the interrupted configuration draft" && resolutionStore.chat.draft == "Selection during configuration", "Cancelled resolution preserves both original and selected drafts")
            resolutionStore.shutdown()

            let lateStartRunner = ConversationRunner(path: fixture, root: root, runtime: runtime)
            lateStartRunner.namespace = "late-start-"; lateStartRunner.holdStart = true
            let lateStartStore = AirshipStore(env: [:], runner: lateStartRunner, preferences: prefs)
            lateStartStore.chat = ChatSession(draftPreferences: prefs)
            lateStartStore.frames["box-a"] = HostStatus(id: "box-a", units: [])
            lateStartStore.beginNew(host: "box-a", folder: "/workspace/project")
            let originalLaunch = lateStartStore.pendingSession!
            let originalLaunchText = "  Original delayed start\nwith exact text.  "
            originalLaunch.text = originalLaunchText
            await originalLaunch.resolution?.value
            let delayedStart = Task { await lateStartStore.launchDraft(originalLaunch) }
            try await until("Original Start response is held", { lateStartRunner.startPending != nil })
            let newerStartUnit = Unit(name: lateStartRunner.name, role: "orchestrator", runtime: runtime, activity: "idle", unit_id: "newer-start-" + runtime, launch_id: "newer-start-launch", conversation_revision: 0)
            lateStartStore.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [newerStartUnit]), ts: nil))
            lateStartStore.openTerminal("box-a", lateStartRunner.name)
            let newerStartTarget = lateStartStore.terminal!
            lateStartStore.chat.draft = "Newer selected draft\t  "
            let newerSession = SessionLaunch(CreateState(name: newerStartUnit.displayName, host: "box-a", runtime: runtime))
            newerSession.target = newerStartTarget; newerSession.launchedUnit = newerStartUnit; newerSession.pendingText = "Newer pending input"
            lateStartStore.sessions[newerStartTarget.id] = newerSession
            let originalStartUnit = Unit(name: lateStartRunner.name, host: "box-a", role: "orchestrator", runtime: runtime, activity: "idle", session_id: runtime == "claude" ? lateStartRunner.session : nil, unit_id: lateStartRunner.unitID, launch_id: lateStartRunner.launchID, conversation_revision: 0)
            let originalStartData = try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(originalStartUnit))
            lateStartRunner.startPending?.resume(returning: .success(.object(["unit": originalStartData]))); lateStartRunner.startPending = nil
            try await until("Delayed original Start proceeds only with its captured first input", { lateStartRunner.pending != nil })
            check(lateStartStore.unitForDisplay(newerStartTarget)?.unit_id == newerStartUnit.unit_id && lateStartStore.frames["box-a"]?.units?.first?.unit_id == newerStartUnit.unit_id && lateStartStore.sessions[newerStartTarget.id] === newerSession, "Late Start cannot replace a newer same-name selected owner or session metadata")
            check(lateStartStore.chat.draft == "Newer selected draft\t  " && !newerSession.submitted && newerSession.pendingText == "Newer pending input", "Original first input never marks or consumes replacement session work")
            let delayedRequest = lateStartRunner.calls.last { $0.first == "send" }!
            check(delayedRequest[1] == originalStartUnit.unit_id && delayedRequest.contains(originalLaunchText), "Delayed first Send retains original immutable owner and exact text")
            lateStartRunner.pending?.resume(returning: .local("operation_outcome_unknown", "Original send needs inspection")); lateStartRunner.pending = nil
            await delayedStart.value
            check(newerSession.pendingText == "Newer pending input" && lateStartStore.chat.inputs.isEmpty && lateStartStore.chat.draft == "Newer selected draft\t  ", "Late original outcome preserves replacement pending text, receipts and next edits")
            let startDrafts = ConversationDrafts(defaults: prefs); startDrafts.configure(durable: true)
            let savedOriginalStart = startDrafts.get("box-a|unit:" + originalStartUnit.unit_id!)
            check(savedOriginalStart.inputs?.last?.text == originalLaunchText && savedOriginalStart.inputs?.last?.phase == .unknown && savedOriginalStart.inputs?.last?.unitID == originalStartUnit.unit_id, "Original unknown input remains durable in its original immutable scope")
            lateStartStore.openTerminal("box-a", originalStartUnit.displayName, unit: originalStartUnit)
            check(lateStartStore.sessions[newerStartTarget.id] === originalLaunch && lateStartStore.chat.inputs.last?.phase == .unknown, "Explicit original-owner reopen recovers its original launch model and receipt")
            lateStartStore.sessions.removeValue(forKey: newerStartTarget.id)
            lateStartStore.ownedSessions.removeAll()
            let metadataCalls = lateStartRunner.calls.filter { $0.first == "models" }.count
            lateStartStore.ensureSession(newerStartTarget)
            let pinnedMetadata = lateStartStore.sessions[newerStartTarget.id]!
            let pinnedRead = pinnedMetadata.metadata
            try await until("Pinned owner roster reads are suspended", { lateStartRunner.calls.filter { $0.first == "models" }.count > metadataCalls })
            check(pinnedMetadata.launchedUnit?.unit_id == originalStartUnit.unit_id, "Session metadata is created from the displayed original owner despite same-name feed reuse")
            lateStartStore.openTerminal("box-a", newerStartUnit.displayName, unit: newerStartUnit)
            lateStartStore.ensureSession(newerStartTarget)
            check(lateStartStore.sessions[newerStartTarget.id]?.launchedUnit?.unit_id == newerStartUnit.unit_id && pinnedRead?.isCancelled == true, "Explicit replacement cancels old roster ownership before creating replacement metadata")
            await pinnedRead?.value
            let replacementMetadata = lateStartStore.sessions[newerStartTarget.id]
            var lateBoundReplacement = newerStartUnit; lateBoundReplacement.session_id = "late-metadata-native"
            lateStartStore.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [lateBoundReplacement]), ts: nil))
            lateStartStore.ensureSession(newerStartTarget)
            check(lateStartStore.sessions[newerStartTarget.id] === replacementMetadata, "First native binding does not churn the captured session metadata model")
            lateStartStore.chat.draft = "Existing next edit before original seeding"
            lateStartStore.chat.keepFirstDraft("Earlier launch input", target: newerStartTarget, store: lateStartStore, unit: newerStartUnit)
            check(lateStartStore.chat.draft == "Existing next edit before original seeding", "Late first-draft seeding preserves already edited text")
            var loginUnit = originalStartUnit; loginUnit.blocked = Blocked(kind: "login", fingerprint: "original-login")
            lateStartStore.frames["box-a"]?.units = [loginUnit]
            let loginItem = NeedsYou.items(lateStartStore).first!
            lateStartStore.frames["box-a"]?.units = [newerStartUnit]
            if case .dialog(let host, let target, let blocked, _, _, let owner) = loginItem {
                let card = DialogCard(host: host, target: target, blocked: blocked, owner: owner)
                check(card.restartTarget == originalStartUnit.unit_id && card.target == originalStartUnit.displayName, "Captured sign-in recovery retains the original restart selector and display label")
            } else { check(false, "Captured login item remains a dialog") }
            lateStartStore.shutdown()

            let terminalRunner = ConversationRunner(path: fixture, root: root, runtime: runtime)
            let terminalStore = AirshipStore(env: [:], runner: terminalRunner, preferences: prefs)
            let terminalOriginal = Unit(name: "terminal-shared", runtime: runtime, started: 100, unit_id: "terminal-original", launch_id: "terminal-launch", conversation_revision: 2)
            var terminalReplacement = terminalOriginal; terminalReplacement.unit_id = "terminal-replacement"
            terminalStore.frames["box-a"] = HostStatus(id: "box-a", units: [terminalOriginal])
            terminalStore.openTerminal("box-a", "terminal-shared")
            let terminalTarget = terminalStore.terminal!
            let originalAttachment = terminalStore.terminalAttachment(terminalTarget)
            var releasedAttachment = false
            let oldAttachToken = terminalStore.terminalReader.begin { releasedAttachment = true }
            let oldAttachRead = Task { await terminalStore.terminalReader.read(originalAttachment, token: oldAttachToken, runner: terminalRunner) }
            try await until("Old attachment plan read is suspended", { terminalRunner.attachPending != nil })
            check(terminalRunner.calls.last == ["attach", terminalOriginal.unit_id!, "--dry-run"], "Managed attachment resolves the captured immutable unit")
            let terminalGeneration = terminalStore.termGeneration
            terminalStore.frames["box-a"]?.units = [terminalReplacement]
            terminalStore.openTerminal("box-a", "terminal-shared")
            check(terminalStore.termGeneration != terminalGeneration, "Explicit same-name owner selection invalidates Terminal attachment synchronously")
            check(releasedAttachment && !terminalStore.terminalReader.owns(oldAttachToken) && !terminalStore.ownsTerminalAttachment(originalAttachment), "Replacement synchronously releases the old surface and held attachment ownership")
            terminalRunner.attachPending?.resume(returning: .success(.object(["argv": .array([.string("/synthetic/old-attach")])]))); terminalRunner.attachPending = nil
            let oldAttachResult = await oldAttachRead.value
            check(oldAttachResult == nil && terminalRunner.attachCancelled == 1, "Late old attachment result is rejected and its owned CLI task cancelled")
            let replacementAttachment = terminalStore.terminalAttachment(terminalTarget)
            let replacementToken = terminalStore.terminalReader.begin()
            terminalStore.terminalReader.cancel(oldAttachToken)
            check(terminalStore.terminalReader.owns(replacementToken), "Late old dismantle cannot cancel a new attachment owner")
            terminalReplacement.session_id = "late-terminal-native"
            terminalStore.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [terminalReplacement]), ts: nil))
            check(terminalStore.terminalAttachment(terminalTarget) == replacementAttachment && terminalStore.terminalReader.owns(replacementToken), "First native ID binding preserves the Terminal process and held read")
            terminalReplacement.conversation_revision = 3
            terminalStore.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [terminalReplacement]), ts: nil))
            check(terminalStore.terminalAttachment(terminalTarget) == replacementAttachment && terminalStore.terminalReader.owns(replacementToken), "Same-process clear preserves Terminal continuity independently of Chat history")
            terminalReplacement.launch_id = "new-terminal-launch"
            terminalStore.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [terminalReplacement]), ts: nil))
            check(!terminalStore.terminalReader.owns(replacementToken) && terminalStore.terminalAttachment(terminalTarget) != replacementAttachment, "Launch change synchronously invalidates the prior attachment process")
            let reconnectAttachment = terminalStore.terminalAttachment(terminalTarget)
            terminalStore.reconnectTerminal()
            check(terminalStore.terminalAttachment(terminalTarget).selector == terminalReplacement.unit_id && !terminalStore.ownsTerminalAttachment(reconnectAttachment), "Reconnect retains immutable target and invalidates prior attachment work")
            let rawTarget = TermTarget(host: "box-a", target: "%41", title: "Raw")
            check(TerminalAttachment(target: rawTarget, unit: terminalReplacement, generation: 0).arguments == ["attach", "%41", "--dry-run"], "Raw pane routing remains compatible")
            let shellTarget = TermTarget(host: "box-a", target: terminalOriginal.unit_id!, title: terminalOriginal.displayName, isShell: true)
            check(TerminalAttachment(target: shellTarget, generation: 0).arguments == ["attach", terminalOriginal.unit_id!, "--shell", "--dry-run"], "Independent shell retains its captured managed selector")
            var retiredOnFeedError = false
            let surfaceToken = terminalStore.terminalReader.begin { retiredOnFeedError = true }
            let feedErrorAttachment = terminalStore.terminalAttachment(terminalTarget)
            for reachable in [true, false] {
                let pendingPlan = Task { await terminalStore.terminalReader.read(feedErrorAttachment, token: surfaceToken, runner: terminalRunner) }
                try await until("Attachment read is suspended before a feed error", { terminalRunner.attachPending != nil })
                terminalStore.apply(.hostError(id: "box-a", error: BriefError(code: "offline", message: "Synthetic feed error", reachable: reachable), ts: nil))
                terminalRunner.attachPending?.resume(returning: .success()); terminalRunner.attachPending = nil
                let latePlan = await pendingPlan.value
                check(terminalStore.terminalReader.owns(surfaceToken) && !retiredOnFeedError && terminalStore.terminalAttachment(terminalTarget) == feedErrorAttachment, "Feed error does not retire an existing native surface or schedule an attachment loop")
                check(latePlan == nil && terminalStore.termEnded, "Feed error cancels a pending plan and offers explicit reconnect")
                terminalStore.termEnded = false
                terminalStore.apply(.hostError(id: "box-a", error: BriefError(code: "busy", message: "Synthetic metadata error", reachable: reachable), ts: nil))
                check(!terminalStore.termEnded && !retiredOnFeedError, "A feed error without pending plan leaves the established Terminal transport in control of exit")
                terminalStore.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [terminalReplacement]), ts: nil))
                check(terminalStore.terminalAttachment(terminalTarget) == feedErrorAttachment && !retiredOnFeedError, "Feed recovery preserves established Terminal identity")
            }
            let finalToken = terminalStore.terminalReader.begin()
            terminalStore.shutdown()
            check(!terminalStore.terminalReader.owns(finalToken), "Shutdown releases attachment ownership")

            let moveRunner = ConversationRunner(path: fixture, root: root, runtime: runtime)
            let moveStore = AirshipStore(env: [:], runner: moveRunner, preferences: prefs)
            let moveOriginal = Unit(name: "move-owner", role: "orchestrator", runtime: runtime, activity: "idle", unit_id: "move-original-" + runtime, launch_id: "move-launch")
            var moveReplacement = moveOriginal; moveReplacement.unit_id = "move-replacement-" + runtime
            moveStore.frames = ["box-a": HostStatus(id: "box-a", reachable: true, units: [moveOriginal]), "box-b": HostStatus(id: "box-b", reachable: true, units: [])]
            let capturedMove = Palette.commands(moveStore).first { $0.id == "move-box-a:move-owner" }!
            moveStore.frames["box-a"]?.units = [moveReplacement]
            capturedMove.run()
            guard case .move(let capturedPending) = moveStore.sheet else { preconditionFailure("Captured Move opens its sheet") }
            let draggedSource = MoveSource.decode(capturedPending.source.payload)!
            var moveState = MoveSheetState(pending: PendingMove(source: draggedSource, to: "box-b"))
            let moveRequest = moveState.request
            let moveCheckID = moveState.beginCheck()
            let moveCheck = Task { await moveRunner.run(moveRequest.arguments(check: true), host: nil) }
            try await until("Captured Move preflight is suspended", { moveRunner.movePending != nil })
            check(moveRunner.calls.last?.prefix(3) == ["move", "check", "box-a:" + moveOriginal.unit_id!], "Held Move preflight retains immutable source through captured menu and drag serialization")
            moveStore.frames["box-a"]?.units = []
            let moveReport = MoveReport(verdict: "ok", checks: [])
            moveRunner.movePending?.resume(returning: .success(try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(moveReport)))); moveRunner.movePending = nil
            let moveChecked = await moveCheck.value
            moveState.completeCheck(moveCheckID, request: moveRequest, report: moveChecked.data(as: MoveReport.self))
            check(moveState.checked && moveState.canMove && moveState.pending.source.name == moveOriginal.displayName, "Held preflight keeps the captured request and original human label despite missing feed row")
            let finalMove = Task { await moveStore.action(moveState.argv()) }
            try await until("Captured Move dispatch is suspended", { moveRunner.movePending != nil })
            check(moveRunner.calls.last?.prefix(2) == ["move", "box-a:" + moveOriginal.unit_id!], "Final Move dispatch retains the same original immutable source")
            moveRunner.movePending?.resume(returning: .success()); moveRunner.movePending = nil
            _ = await finalMove.value
            moveStore.beginDrag(draggedSource)
            try await until("Dragged original Move source checks destinations", { moveRunner.movePending != nil })
            check(moveRunner.calls.last == ["move", "check", "box-a:" + moveOriginal.unit_id!, "--to", "all"], "Host drag preflight also preserves immutable source ownership")
            moveStore.shutdown()
            let moveToast = moveStore.toast?.message
            moveRunner.movePending?.resume(returning: .local("late_move_check", "Late failed preflight")); moveRunner.movePending = nil
            try await until("Shutdown cancels the owned drag preflight", { moveRunner.cancelledMoves == 1 })
            check(moveStore.toast?.message == moveToast && moveStore.dropChecks.isEmpty, "Late drag preflight cannot publish after shutdown")

            let actionRunner = ConversationRunner(path: fixture, root: root, runtime: runtime)
            actionRunner.namespace = "action-"; actionRunner.holdActions = true
            let actionStore = AirshipStore(env: [:], runner: actionRunner, preferences: prefs)
            actionStore.chat = ChatSession(draftPreferences: prefs)
            let actionUnit = Unit(name: actionRunner.name, role: "orchestrator", runtime: runtime, activity: "idle", unit_id: actionRunner.unitID, launch_id: actionRunner.launchID, conversation_revision: 0)
            let actionTarget = TermTarget(host: "box-a", target: actionUnit.displayName, title: actionUnit.displayName)
            var actionReplacement = actionUnit
            actionReplacement.unit_id = "action-replacement-" + runtime; actionReplacement.launch_id = "replacement-launch"
            actionStore.frames[actionTarget.host] = HostStatus(id: actionTarget.host, reachable: true, units: [actionUnit])
            actionStore.openTerminal(actionTarget.host, actionTarget.target)
            ShellState.shared.selection = .unit(host: actionTarget.host, name: actionTarget.target)
            let closing = Task { await UnitActions.run(actionTarget.host, actionUnit, actionStore, closing: true) }
            try await until("Close awaits its original action result", { actionRunner.actionPending != nil })
            let closeRequest = actionRunner.calls.last!
            actionStore.apply(.host(id: actionTarget.host, status: HostStatus(id: actionTarget.host, reachable: true, units: [actionReplacement]), ts: nil))
            let pinnedAction = ShellActions.currentUnit(actionStore)?.1.unit_id
            actionStore.openTerminal(actionTarget.host, actionTarget.target)
            actionStore.chat.draft = "Replacement action draft"
            actionRunner.actionPending?.resume(returning: .success(.object(["history": .object(["id": .string("original-archive")])]))); actionRunner.actionPending = nil
            await closing.value
            check(actionStore.terminal?.id == actionTarget.id && actionStore.unitForDisplay(actionTarget)?.unit_id == actionReplacement.unit_id && actionStore.chat.draft == "Replacement action draft", "Held Close cannot close a newly selected same-name immutable owner")
            check(closeRequest == ["close", actionUnit.unit_id!] && pinnedAction == actionUnit.unit_id, "Lifecycle commands and keyboard actions keep the displayed original immutable owner across feed name reuse")
            actionStore.toast?.undo?()
            try await until("Bring back uses the original archive", { actionRunner.actionPending != nil })
            check(actionRunner.calls.last == ["history", "resume", "original-archive"], "Close undo retains the original archive identity")
            let otherAction = Unit(name: "other-action-" + runtime, role: "agent", runtime: runtime, activity: "idle", unit_id: "other-action-" + runtime, launch_id: "other-launch")
            actionStore.apply(.host(id: actionTarget.host, status: HostStatus(id: actionTarget.host, reachable: true, units: [actionReplacement, otherAction]), ts: nil))
            actionStore.openTerminal(actionTarget.host, otherAction.displayName)
            actionStore.chat.draft = "Other selected work"
            let restoredUnit = Unit(name: actionUnit.displayName, role: "orchestrator", runtime: runtime, activity: "idle", unit_id: "restored-action-" + runtime, launch_id: "restored-launch")
            let restoredData = try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(restoredUnit))
            actionRunner.actionPending?.resume(returning: .success(.object(["unit": restoredData]))); actionRunner.actionPending = nil
            try await until("Undo action completes without changing newer selection", { actionStore.toast?.undo == nil })
            check(actionStore.terminal?.target == otherAction.displayName && actionStore.chat.draft == "Other selected work", "Held undo completion cannot replace a newer selected conversation")
            actionStore.frames[actionTarget.host]?.units = [actionUnit]
            actionStore.openTerminal(actionTarget.host, actionTarget.target)
            let stopping = Task { await UnitActions.run(actionTarget.host, actionUnit, actionStore, closing: false) }
            try await until("Stop awaits its original action result", { actionRunner.actionPending != nil })
            check(actionRunner.calls.last == ["stop", actionUnit.unit_id!], "Stop uses the captured immutable unit")
            actionRunner.actionPending?.resume(returning: .success()); actionRunner.actionPending = nil
            await stopping.value
            actionStore.apply(.host(id: actionTarget.host, status: HostStatus(id: actionTarget.host, reachable: true, units: [actionReplacement]), ts: nil))
            actionStore.openTerminal(actionTarget.host, actionTarget.target)
            actionStore.toast?.undo?()
            try await until("Stop undo awaits the original restart", { actionRunner.actionPending != nil })
            check(actionRunner.calls.last == ["restart", actionUnit.unit_id!], "Stop undo cannot restart a same-name replacement")
            actionRunner.actionPending?.resume(returning: .success()); actionRunner.actionPending = nil
            try await until("Stop undo settles", { actionStore.toast?.undo == nil })
            check(actionStore.unitForDisplay(actionTarget)?.unit_id == actionReplacement.unit_id, "Stop undo does not steal the current selection")
            actionStore.frames[actionTarget.host]?.units = [actionUnit]
            actionStore.openTerminal(actionTarget.host, actionTarget.target)
            let capturedRestart = Palette.commands(actionStore).first { $0.id == "restart-" + actionTarget.host + ":" + actionTarget.target }!
            actionStore.apply(.host(id: actionTarget.host, status: HostStatus(id: actionTarget.host, reachable: true, units: [actionReplacement]), ts: nil))
            capturedRestart.run()
            try await until("Captured palette restart reaches its original owner", { actionRunner.actionPending != nil })
            check(actionRunner.calls.last == ["restart", actionUnit.unit_id!], "A captured palette action cannot retarget a reused display name")
            actionRunner.actionPending?.resume(returning: .success()); actionRunner.actionPending = nil
            try await until("Palette restart settles", { actionStore.toast?.undo == nil })
            ShellActions.perform(.restart, actionStore)
            try await until("Keyboard restart reaches its displayed owner", { actionRunner.actionPending != nil })
            check(actionRunner.calls.last == ["restart", actionUnit.unit_id!], "Keyboard restart keeps the mounted original unit across name reuse")
            actionRunner.actionPending?.resume(returning: .success()); actionRunner.actionPending = nil
            await Task.yield()
            let closeAgain = Task { await UnitActions.run(actionTarget.host, actionUnit, actionStore, closing: true) }
            try await until("Original close is captured again", { actionRunner.actionPending != nil })
            actionRunner.actionPending?.resume(returning: .success(.object(["history": .object(["id": .string("returned-archive")])]))); actionRunner.actionPending = nil
            await closeAgain.value
            actionStore.openTerminal(actionTarget.host, actionTarget.target)
            actionStore.toast?.undo?()
            try await until("Bring back retains its unchanged selection", { actionRunner.actionPending != nil })
            actionRunner.actionPending?.resume(returning: .success(.object(["unit": restoredData]))); actionRunner.actionPending = nil
            try await until("Returned immutable unit mounts before a late feed row", { actionStore.unitForDisplay(actionTarget)?.unit_id == restoredUnit.unit_id })
            check(actionStore.chat.history.items.isEmpty && actionStore.unitForDisplay(actionTarget)?.launch_id == restoredUnit.launch_id, "Undo mounts the authenticated returned unit without switching to a stale same-name feed row or fabricating history")
            actionStore.shutdown(); ShellState.shared.selection = nil
            let lossRunner = ConversationRunner(path: fixture, root: root, runtime: runtime)
            lossRunner.namespace = "loss-"
            try FileManager.default.createDirectory(at: lossRunner.directory, withIntermediateDirectories: true)
            let lossUnit = Unit(name: lossRunner.name, role: "orchestrator", runtime: runtime, activity: "idle", session_id: lossRunner.session, unit_id: lossRunner.unitID, launch_id: lossRunner.launchID, conversation_revision: 0)
            let lossStore = AirshipStore(env: [:], runner: lossRunner, preferences: prefs)
            lossStore.chat = ChatSession(draftPreferences: prefs)
            lossStore.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [lossUnit])
            lossStore.openTerminal("box-a", lossRunner.name)
            let lossTarget = lossStore.terminal!
            let lossPage: [String: Any] = ["unit_id": lossRunner.unitID, "launch_id": lossRunner.launchID, "conversation_revision": 0, "session_id": lossRunner.session, "events": [["id": "before-loss", "kind": "assistant", "text": "Earlier reply"]]]
            let lossPageBytes = try JSONSerialization.data(withJSONObject: lossPage)
            try lossPageBytes.write(to: lossRunner.transcript)
            await lossStore.chat.open(lossTarget, store: lossStore)
            try await until("Loss test reads its original page and single follower", { lossStore.chat.history.items.contains { $0.id == "before-loss" } && lossRunner.callsOnDisk().count == 2 })
            lossStore.chat.draft = "Next ordinary text\n\t  "
            lossStore.chat.draftAttachments = [nextFile]
            lossStore.chat.inputs = [ConversationInput(text: "Original unknown input", command: ["send", lossRunner.unitID], operationID: "loss-original", unitID: lossRunner.unitID, launchID: lossRunner.launchID, conversationRevision: 0, phase: .unknown)]
            let lossInput = lossStore.chat.inputs[0]
            let heldLossPage = Task { await lossStore.chat.latest(lossTarget, store: lossStore) }
            try await until("Optional tail read is held before stream loss", { lossRunner.transcriptPending != nil })
            let damaged = #"{"schema":"airship/v1","event":{"type":"transcript","data":{"text":"Missing required identity"}}}"# + "\n" + #"{"schema":"airship/v1","event":{"type":"transcript","data":{"id":"after-loss","kind":"assistant","text":"Later reply"}}}"# + "\n"
            try Data(damaged.utf8).write(to: lossRunner.directory.appendingPathComponent("stream-loss"))
            try await until("Known stream loss is visible while an optional read remains held", { lossStore.chat.failure?.error?.details?["resync"]?.bool == true && lossStore.chat.ended })
            check(lossStore.chat.history.items.isEmpty && !lossStore.chat.loading && lossStore.chat.draft == "Next ordinary text\n\t  " && lossStore.chat.draftAttachments == [nextFile] && lossStore.chat.inputs.first?.id == lossInput.id && lossStore.chat.inputs.first?.phase == .unknown, "Stream loss clears incomplete history while preserving exact next draft and original uncertainty")
            lossRunner.transcriptPending?.resume(returning: .success(try JSONDecoder().decode(JSONValue.self, from: lossPageBytes))); lossRunner.transcriptPending = nil
            await heldLossPage.value
            check(lossStore.chat.history.items.isEmpty && lossStore.chat.failure != nil, "Late optional page cannot erase stream loss or repopulate incomplete history")
            try await until("Stream loss retires every original owned child", { lossRunner.callsOnDisk().allSatisfy { row in guard let pid = row["pid"] as? Int32 else { return false }; return kill(pid, 0) != 0 } })
            lossStore.chat.reconnect(lossTarget, store: lossStore)
            try await Task.sleep(for: .milliseconds(100))
            check(lossRunner.callsOnDisk().count == 2 && lossRunner.calls.filter { $0.first == "send" }.isEmpty, "Loss does not trigger automatic follower retries or input replay")
            try FileManager.default.removeItem(at: lossRunner.directory.appendingPathComponent("stream-loss"))
            await lossStore.chat.open(lossTarget, store: lossStore)
            try await until("Explicit reconnect reloads authoritative history with one new follower", { lossStore.chat.failure == nil && lossStore.chat.history.items.contains { $0.id == "before-loss" } && lossRunner.callsOnDisk().count == 4 })
            check(lossStore.chat.inputs.first?.id == lossInput.id && lossStore.chat.inputs.first?.phase == .unknown && lossStore.chat.draft == "Next ordinary text\n\t  ", "Explicit history resync never retries or rewrites input")
            lossStore.shutdown()
            try await until("Loss recovery shutdown releases all owned children", { lossRunner.callsOnDisk().allSatisfy { row in guard let pid = row["pid"] as? Int32 else { return false }; return kill(pid, 0) != 0 } })
        }
        print("Conversation lifecycle harness: \(checks) checks passed")
    }
}
