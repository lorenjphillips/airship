import Foundation

@MainActor private final class ConversationRunner: CLIRunner {
    nonisolated let path: String?
    let root: URL
    let runtime: String
    var calls: [[String]] = []
    var pending: CheckedContinuation<Envelope, Never>?
    var queue = MessageQueue()
    var operation = JSONValue.object([:])
    var modelsCancelled = 0
    let name: String
    var session: String { "native-" + runtime }
    init(path: String, root: URL, runtime: String) {
        self.path = path; self.root = root; self.runtime = runtime; name = "conversation-" + runtime
    }
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(args)
        switch args.first {
        case "config": return .success(.object(["config": .object(["defaults": .object(["orchestrator_runtime": .string(runtime)])])]))
        case "models":
            do { try await Task.sleep(for: .seconds(20)) }
            catch { modelsCancelled += 1 }
            return .success()
        case "start":
            var unit: [String: JSONValue] = ["host": .string("box-a"), "name": .string(name), "runtime": .string(runtime), "role": .string("orchestrator"), "activity": .string("starting"), "started": .number(100)]
            if runtime == "claude" { unit["session_id"] = .string(session) }
            return .success(.object(["unit": .object(unit)]))
        case "send": return await withCheckedContinuation { pending = $0 }
        case "queue": return .success(try! JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(queue)))
        case "operation": return .success(.object(["operation": operation]))
        default: return .success()
        }
    }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached process") }
    var directory: URL { root.appendingPathComponent(name) }
    var transcript: URL { directory.appendingPathComponent("transcript.json") }
    func callsOnDisk() -> [[String: Any]] {
        ((try? FileManager.default.contentsOfDirectory(at: directory.appendingPathComponent("calls"), includingPropertiesForKeys: nil)) ?? []).compactMap { try? JSONSerialization.jsonObject(with: Data(contentsOf: $0)) as? [String: Any] }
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
            store.chat = ChatSession(draftPreferences: prefs)
            store.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [])
            store.beginNew(host: "box-a", folder: "/workspace/project")
            let launch = store.pendingSession!
            let exact = "  First exact message\nwith another line.  "
            launch.text = exact
            await launch.resolution?.value
            check(!FileManager.default.fileExists(atPath: runner.transcript.path), "No native transcript is pre-created")
            let sending = Task { await store.launchDraft(launch) }
            try await until("First send bypasses optional roster and transcript", { runner.pending != nil })
            let target = launch.target!
            check(!store.launchBusy && !runner.calls.contains { $0.first == "wait" }, "New is released before input acceptance")
            check(store.chat.draft.isEmpty && store.chat.inputs.last?.phase == .submitting && store.chat.inputs.last?.text == exact, "Local request has exact text and is not accepted yet")
            await store.chat.open(target, store: store)
            try await until("Missing transcript starts exactly one follower", { runner.callsOnDisk().count == 2 })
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
            runner.queue = MessageQueue(revision: 2, messages: [QueuedMessage(id: "message-1", text: exact, status: "delivered", created: created, delivered_at: created + 1, session_id: runner.session, operation: "operation-1")])
            let unit = Unit(name: runner.name, role: "orchestrator", runtime: runtime, activity: "working", session_id: runner.session, started: 100, queue: runner.queue)
            store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [unit]), ts: nil))
            try await until("First user and assistant arrive through the production follower", { store.chat.history.items.contains { $0.id == "first-reply" } })
            check(store.chat.inputs.last?.transcriptEvent == "new-user", "Receipt matches new native user event with host time, excluding old identical text")
            check(store.chat.draft == "Next draft edited during acceptance" && store.chat.draftAttachments == [nextFile], "First reply never clears next draft")
            store.closeTerminal(); store.openTerminal(target.host, target.target)
            await store.chat.open(target, store: store)
            try await until("Reopen restores the same native history", { store.chat.history.items.contains { $0.id == "first-reply" } })
            check(store.chat.inputs.last?.messageID == "message-1" && store.chat.draftAttachments == [nextFile], "Reopen preserves receipt and attachment identity")
            store.chat.send(target, store: store)
            try await until("Continued message reaches submission", { runner.pending != nil })
            var unknown = Envelope.local("not_submitted", "Native receipt has not arrived", hint: "Inspect original operation")
            unknown.error?.details = .object(["operation_id": .string("operation-2"), "inspect": .string("airship operation show operation-2")])
            runner.pending?.resume(returning: unknown); runner.pending = nil
            try await until("Unknown send becomes inspectable", { !store.chat.sending })
            let attempted = store.chat.inputs.last!
            check(attempted.phase == .unknown && attempted.attachments == [nextFile] && store.chat.sendUncertain, "Real not_submitted outcome retains exact input and fences replay")
            let count = runner.calls.filter { $0.first == "send" }.count
            store.chat.send(target, store: store)
            await Task.yield()
            check(runner.calls.filter { $0.first == "send" }.count == count, "Unknown input is never resent")
            store.chat.close()
            store.chat = ChatSession(draftPreferences: prefs)
            store.chat.selectDraft(target, store: store)
            check(store.chat.sendUncertain && store.chat.inputs.last?.operationID == "operation-2", "Relaunch retains operation and replay fence")
            runner.operation = .object(["id": .string("operation-2"), "phase": .string("succeeded"), "outcome": .string("confirmed"), "result": .object(["result": .string("sent"), "message_id": .string("message-2")])])
            runner.queue.messages?.append(QueuedMessage(id: "message-2", text: attempted.text, status: "delivered", created: created + 3, delivered_at: created + 4, session_id: runner.session, operation: "operation-2"))
            await store.chat.inspectInput(attempted, target: target, store: store)
            check(store.chat.inputs.last?.phase == .delivered && !store.chat.sendUncertain && runner.calls.filter { $0.first == "send" }.count == count, "Inspection reconciles the same durable message without input")
            store.chat.draft = "Draft predating this client"
            store.chat.inputs = []
            store.chat.sendFailure = nil
            runner.queue.messages = [QueuedMessage(id: "prior-client-message", text: "Previously accepted input", status: "delivery_unknown", created: created, session_id: runner.session, operation: "prior-client-operation")]
            await store.chat.inspectQueue(target, store: store)
            check(store.chat.queue(nil).messages?.first?.id == "prior-client-message" && store.chat.inputs.isEmpty, "Accepted host row remains inspectable without fabricating a local send")
            check(store.chat.draft == "Draft predating this client" && !store.chat.canSubmit(target, store: store), "Older client unknown queue preserves draft and blocks duplicate input")
            store.shutdown()
            try await until("Owned transcript children stop on shutdown", { runner.callsOnDisk().allSatisfy { row in guard let pid = row["pid"] as? Int32 else { return false }; return kill(pid, 0) != 0 } })
        }
        print("Conversation lifecycle harness: \(checks) checks passed")
    }
}
