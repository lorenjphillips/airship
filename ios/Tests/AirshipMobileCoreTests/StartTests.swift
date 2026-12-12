import Foundation
@testable import AirshipMobileCore

@MainActor
final class StartTests {
    private func connect(_ transport: RecordingTransport) async throws -> MobileStore {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        try await eventually { !store.warmingCatalog }
        return store
    }

    private func review(_ store: MobileStore) throws -> StartReview {
        store.reviewStart()
        return try require(store.startReview)
    }

    func testDemo() async throws {
        let demo = DemoTransport()
        let transport = RecordingTransport { try await demo.data(for: $0) }
        let store = try await connect(transport)
        let prompt = "  --idle 🌱\n e\u{301}  "
        store.editThread(.folder(LaunchFolder(host: "workshop", path: "/demo/Garden")))
        store.editThread(.role("orchestrator"))
        store.editThread(.worktree(true))
        store.editThread(.runtime("stub"))
        store.editThread(.account("stub:studio"))
        store.editThread(.model(.listed(ModelChoice(model: "sample-large", provider: ""))))
        store.editThread(.effort("high"))
        store.editThread(.prompt(prompt))
        let first = try review(store)
        try expectEqual(first.hostLabel, "Workshop (workshop)")
        try expectEqual(first.permissions.mode, "ask")
        try expectTrue(first.summary.contains("stub:studio") && first.worktree)
        try expectEqual(first.requestID.count, 32)
        async let duplicate: Void = store.confirmStart(first)
        await store.confirmStart(first)
        await duplicate
        let writes = await transport.requests.filter { $0.httpMethod == "POST" }
        try expectEqual(writes.count, 1)
        let request = try require(writes.first)
        try expectEqual(request.url?.absoluteString, "https://demo.invalid/v1/start")
        try expectEqual(request.httpBody, first.body)
        let fields = try JSONDecoder().decode([String:String].self, from: first.body)
        try expectEqual(fields, ["host":"workshop","role":"orchestrator","cwd":"/demo/Garden","worktree":"yes",
            "runtime":"stub","account":"stub:studio","model":"sample-large","provider":"","effort":"high",
            "request_id":first.requestID,"prompt":prompt])
        let target = try require(store.takeStartedThread())
        try expectEqual(target.unit, first.name)
        try expectNil(store.takeStartedThread())
        try expectTrue(store.threadDraft.pristine)
        await store.selectUnit(target, owner: UUID())
        try expectEqual(store.timelineTarget, target)
        try expectEqual(store.timeline.events.map(\.kind), ["user"])
        try expectEqual(Array(try require(store.timeline.events.first?.text).utf8), Array(prompt.utf8))
        store.editThread(.tier("review"))
        let idle = try review(store)
        try expectTrue(idle.requestID != first.requestID)
        try expectEqual(try JSONDecoder().decode([String:String].self, from: idle.body),
            ["host":"workshop","role":"agent","cwd":idle.folder.path,"tier":"review","idle":"yes","request_id":idle.requestID])
        await store.confirmStart(idle)
        let second = try require(store.takeStartedThread())
        try expectEqual(store.unit(second)?.activity, "idle")
        try expectTrue(second != target)
    }

    func testInvalidation() async throws {
        let demo = DemoTransport()
        let mode = LockedBox("")
        let transport = RecordingTransport { request in
            let result = try await demo.data(for: request)
            guard request.url?.lastPathComponent == "status" else { return result }
            var envelope = try JSONDecoder().decode(Envelope<StatusData>.self, from: result.data)
            switch mode.get() {
            case "full": envelope.data?.hosts?[0].capacity?.used = 6
            case "policy": envelope.data?.hosts?[0].permissions?.mode = "unattended"
            case "disabled": envelope.mobile_capabilities?.removeAll { $0 == .start }
            case "stale": envelope.data?.hosts?[0].stale_s = 5
            default: break
            }
            return HTTPResult(data: try JSONEncoder().encode(envelope), response: result.response)
        }
        let store = try await connect(transport)
        let cancelled = try review(store)
        store.cancelStart()
        await store.confirmStart(cancelled)
        let expired = try review(store)
        await store.confirmStart(expired, at: .now + .seconds(301))
        try expectEqual(store.writeStates[.start]?.error?.kind, .invalidInput)
        let changed = try review(store)
        store.editThread(.prompt("hello"))
        await store.confirmStart(changed)
        for text in ["  \n", "a\0", String(repeating: "🌻", count: 4097), String(repeating: "\u{1}", count: 6000)] {
            store.editThread(.prompt(text))
            store.reviewStart()
            try expectNil(store.startReview)
        }
        store.editThread(.prompt(""))
        for role in ["lane", "planner", "unknown"] {
            store.editThread(.role(role))
            store.reviewStart()
            try expectNil(store.startReview)
        }
        store.editThread(.role("agent"))
        for failure in ["full", "disabled", "policy", "stale"] {
            let previous = try review(store)
            mode.set(failure)
            await store.refresh()
            try expectNil(store.startReview)
            if failure != "policy" {
                store.reviewStart()
                try expectNil(store.startReview)
            }
            mode.set("")
            await store.refresh()
            try await eventually { !store.warmingCatalog }
            await store.confirmStart(previous)
        }
        try expectFalse(await transport.requests.contains { $0.httpMethod == "POST" })
    }

    func testUncertain() async throws {
        let demo = DemoTransport()
        let mode = LockedBox("")
        let transport = RecordingTransport { request in
            let result = try await demo.data(for: request)
            guard request.url?.lastPathComponent == "start" else { return result }
            var envelope = try JSONDecoder().decode(Envelope<LaunchReceipt>.self, from: result.data)
            var unit = try require(envelope.data?.unit)
            switch mode.get() {
            case "host": envelope.host = "other"
            case "unit": unit.name = "planner"
            case "id": unit.unit_id = "u-0123456789abcdef0123456789abcdef"
            case "launch": unit.launch_id = String(repeating: "b", count: 32)
            default: throw URLError(.timedOut)
            }
            envelope.data = LaunchReceipt(unit: unit)
            return HTTPResult(data: try JSONEncoder().encode(envelope), response: result.response)
        }
        let store = try await connect(transport)
        store.editThread(.prompt("hello"))
        var key: String?
        for failure in ["timeout","host","unit","id","launch"] {
            mode.set(failure)
            let attempt = try review(store)
            if let key { try expectEqual(attempt.requestID, key) }
            key = attempt.requestID
            await store.confirmStart(attempt)
            try expectTrue(store.writeStates[.start]?.isUncertain == true)
            try expectTrue(store.startInspection?.contains("Status lists workshop:" + attempt.name) == true)
            try expectNil(store.takeStartedThread())
            try expectEqual(store.threadDraft.prompt, "hello")
            store.reviewStart()
            try expectNil(store.startReview)
            await store.refresh()
            store.acknowledgeUncertain(.start)
        }
        store.editThread(.prompt("new"))
        try expectTrue(try review(store).requestID != key)
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 5)
        try expectEqual(store.host("workshop")?.capacity?.used, 4)
    }

    func testDisconnect() async throws {
        let demo = DemoTransport()
        let gate = GatedTransport()
        let transport = RecordingTransport { request in
            if request.url?.lastPathComponent == "start" { _ = try await gate.data(for: request) }
            return try await demo.data(for: request)
        }
        let store = try await connect(transport)
        await gate.hold("start")
        let choice = try review(store)
        let pending = Task { await store.confirmStart(choice) }
        await gate.waitFor("start")
        try expectTrue(store.startingThread)
        store.reviewStart()
        try expectNil(store.startReview)
        await store.confirmStart(choice)
        store.disconnect()
        await store.startDemo()
        try await gate.release("start")
        await pending.value
        try expectNil(store.takeStartedThread())
        try expectNil(store.writeStates[.start])
        try expectNil(store.directory.session(named: choice.name, on: "workshop"))
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 1)
    }
}
