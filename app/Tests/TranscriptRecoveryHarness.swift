import Foundation

@MainActor private final class TranscriptReadRunner: CLIRunner {
    nonisolated let path: String?
    var pending: CheckedContinuation<Envelope, Never>?
    var calls: [[String]] = []
    init(path: String) { self.path = path }
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(args)
        if args.first == "transcript" { return await withCheckedContinuation { pending = $0 } }
        return .success()
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { .local("refused", "Fixture has no detached effects") }
}

@main struct TranscriptRecoveryHarness {
    @MainActor static func main() async throws {
        guard let executable = ProcessInfo.processInfo.environment["AIRSHIP_CONVERSATION_FIXTURE"], let path = ProcessInfo.processInfo.environment["AIRSHIP_CONVERSATION_ROOT"] else { throw NSError(domain: "ContainedFixtureMissing", code: 1) }
        var checks = 0
        func check(_ value: Bool, _ label: String) throws {
            guard value else { throw NSError(domain: label, code: 1) }
            checks += 1
        }
        for runtime in ["claude", "codex"] {
            func until(_ stage: String, _ predicate: () -> Bool) async throws {
                let ready = try await FixtureEvent.waitUntil(predicate)
                try check(ready, "Timed out waiting for \(runtime) transcript \(stage)")
            }
            let runner = TranscriptReadRunner(path: executable)
            let prefs = UserDefaults(suiteName: "transcript-recovery-" + UUID().uuidString)!
            let store = AirshipStore(env: [:], runner: runner, preferences: prefs)
            store.chat = ChatSession(draftPreferences: prefs, durableDrafts: false)
            defer { store.shutdown() }
            let unit = Unit(name: "reader-" + runtime, role: "orchestrator", runtime: runtime, activity: "idle", session_id: "native-" + runtime, unit_id: "reader-unit-" + runtime, launch_id: "reader-launch", conversation_revision: 0)
            let directory = URL(fileURLWithPath: path).appendingPathComponent(unit.unit_id!)
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            let identity: [String: JSONValue] = ["unit_id": .string(unit.unit_id!), "launch_id": .string(unit.launch_id!), "conversation_revision": .number(0), "session_id": .string(unit.session_id!)]
            var page = identity
            page["events"] = .array([.object(["id": .string("original"), "kind": .string("assistant"), "text": .string("Original reply"), "future": .bool(true)])])
            page["before"] = .string("earlier-cursor")
            try JSONEncoder().encode(JSONValue.object(page)).write(to: directory.appendingPathComponent("transcript.json"))
            let loss = directory.appendingPathComponent("stream-loss")
            func writeFrame(_ frame: JSONValue) throws {
                var data = try JSONEncoder().encode(frame); data.append(10); try data.write(to: loss)
            }
            func children() -> [Int32] {
                ((try? FileManager.default.contentsOfDirectory(at: directory.appendingPathComponent("calls"), includingPropertiesForKeys: nil)) ?? []).compactMap { file in
                    (try? JSONSerialization.jsonObject(with: Data(contentsOf: file)) as? [String: Any])?["pid"] as? Int32
                }
            }
            func checkExit(_ stage: String) async throws {
                let exited = try await FixtureEvent.followersExited(in: directory, children)
                try check(exited, "\(runtime) follower did not exit within four seconds \(stage)")
            }
            store.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [unit])
            store.openTerminal("box-a", unit.displayName)
            let target = store.terminal!
            let exact = "Ordinary next text\n\t  "
            let file = DraftAttachment(path: "/synthetic/origin.txt", name: "origin.txt", size: 3, kind: "file")
            store.chat.draft = exact; store.chat.draftAttachments = [file]
            let input = ConversationInput(text: "Original uncertain work", command: ["send", unit.unit_id!], operationID: "original-operation", unitID: unit.unit_id, launchID: unit.launch_id, conversationRevision: 0, phase: .unknown)
            store.chat.inputs = [input]
            for attempt in 1...2 {
                try writeFrame(.object(["schema": .string(Schema.id), "event": .object(["type": .string("transcript_reset"), "data": .object(identity)])]))
                await store.chat.open(target, store: store)
                try await until("reset limit on open \(attempt)") { store.chat.failure != nil || children().count > attempt * 2 }
                try check(store.chat.failure?.error?.details?["resync"]?.bool == true && store.chat.ended && children().count == attempt * 2, "Repeated identity resets get one automatic reload per explicit open")
                try await checkExit("after reset \(attempt)")
                await store.chat.open(target, store: store, restarting: false)
                store.chat.reconnect(target, store: store)
                try await Task.sleep(for: .milliseconds(100))
                try check(children().count == attempt * 2 && store.chat.history.items.isEmpty, "Automatic reopen cannot renew an exhausted reset budget")
            }
            for code in ["resync_required", "cursor_expired"] {
                let count = children().count
                let frame: JSONValue = code == "resync_required"
                    ? .object(["schema": .string(Schema.id), "event": .object(["type": .string(code)])])
                    : .object(["schema": .string(Schema.id), "ok": .bool(false), "error": .object(["code": .string(code), "message": .string("Reload required")])])
                try writeFrame(frame)
                await store.chat.open(target, store: store)
                try await until("resync after \(code)") { store.chat.failure != nil || children().count > count + 1 }
                try check(store.chat.failure?.error?.details?["resync"]?.bool == true && children().count == count + 1 && store.chat.ended, "Protocol resync outcomes require visible explicit recovery")
                try await checkExit("after \(code)")
            }
            try FileManager.default.removeItem(at: loss)
            for fromSearch in [true, false] {
                await store.chat.open(target, store: store)
                try await until("initial history before \(fromSearch ? "search" : "paging")") { !store.chat.loading && store.chat.history.items.contains { $0.id == "original" } }
                if fromSearch {
                    let hit = HistoryHit(host: "box-a", unit: unit.unit_id!, session_id: unit.session_id!, event_id: "original", snippet: "Original reply")
                    store.historyHit = hit
                    let reading = Task { await store.chat.showHit(hit, target: target, store: store) }
                    try await until("suspended search request") { runner.pending != nil }
                    runner.pending?.resume(returning: .success(.object(page))); runner.pending = nil
                    await reading.value
                    try check(store.chat.contextSession == unit.session_id && store.chat.history.browsing, "Current-session search enters browsing context")
                }
                for batch in 0..<6 {
                    let reading = Task { await store.chat.earlier(target, store: store) }
                    try await until("suspended earlier page \(batch)") { runner.pending != nil }
                    var older = identity
                    older["before"] = .string("earlier-\(batch)")
                    older["events"] = .array((0..<100).map { .object(["id": .string("older-\(batch)-\($0)"), "kind": .string("assistant"), "text": .string("Earlier reply")]) })
                    runner.pending?.resume(returning: .success(.object(older))); runner.pending = nil
                    try check(await reading.value, "Successful prepend can restore its anchor")
                }
                try check(store.chat.history.needsLatest && store.chat.history.browsing && !store.chat.history.items.contains { $0.id == "original" }, "Backward paging evicts the live tail")
                await store.chat.latest(target, store: store)
                try await until("latest page after \(fromSearch ? "search" : "paging")") { !store.chat.loading }
                try check(store.chat.failure == nil && store.chat.contextSession == nil && store.historyHit == nil, "Return to latest clears search context")
                try check(!store.chat.history.browsing && !store.chat.history.needsLatest && store.chat.history.pending == 0 && store.chat.history.items.map(\.id) == ["original"], "Return to latest replaces evicted history with the fresh current-session tail")
            }
            for method in ["earlier", "full-event", "full-page", "hit"] {
                await store.chat.open(target, store: store)
                try await until("initial history before \(method)") { !store.chat.loading && store.chat.history.items.contains { $0.id == "original" } }
                let reading = Task {
                    switch method {
                    case "earlier": _ = await store.chat.earlier(target, store: store)
                    case "hit": await store.chat.showHit(HistoryHit(host: "box-a", unit: unit.unit_id!, session_id: unit.session_id!, event_id: "original", snippet: "Original reply"), target: target, store: store)
                    default: await store.chat.full(store.chat.history.items.first { $0.id == "original" }!, target: target, store: store)
                    }
                }
                try await until("suspended \(method) request") { runner.pending != nil }
                var malformed = page
                malformed["events"] = .array([.object(["id": .string("before")]), .object(["text": .string("Missing identity")]), .object(["id": .string("after")])])
                let response: JSONValue = method == "full-event" ? .object(["id": .string("original"), "text": .bool(false)]) : .object(malformed)
                runner.pending?.resume(returning: .success(response)); runner.pending = nil
                await reading.value
                try check(store.chat.failure?.error?.details?["resync"]?.bool == true && store.chat.history.items.isEmpty && store.chat.ended, "Malformed direct \(method) response cannot hide a missing event or report successful continuity")
                try await checkExit("after malformed \(method)")
            }
            try check(store.chat.draft == exact && store.chat.draftAttachments == [file] && store.chat.inputs.first?.id == input.id && store.chat.inputs.first?.phase == .unknown && store.chat.sessionIdentity(target, store: store) == unit.session_id, "Read recovery preserves exact drafts, attachments, native ownership and uncertain input")
            try check(runner.calls.allSatisfy { $0.first != "send" }, "Read recovery never replays input")
            await store.chat.open(target, store: store)
            try await until("history after explicit recovery") { store.chat.failure == nil && store.chat.history.items.contains { $0.id == "original" } }
            store.shutdown()
            try await checkExit("at shutdown")
        }
        print("Transcript recovery harness: \(checks) checks passed")
    }
}
