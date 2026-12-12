import Foundation
@testable import AirshipMobileCore

@MainActor
final class LaneTests {
    private func connect(_ transport: RecordingTransport) async throws -> MobileStore {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        store.openLaneDraft(on: "workshop")
        try await eventually { !store.warmingCatalog }
        store.laneDraft.role = "inspect"
        store.laneDraft.reference = "42"
        return store
    }

    func testLaunch() async throws {
        let demo = DemoTransport()
        let transport = RecordingTransport { try await demo.data(for: $0) }
        let store = try await connect(transport)
        try expectEqual(store.laneOptions.roles, ["inspect"])
        try expectFalse(store.threadSelection?.picker.roles.contains("inspect") == true)
        let task = "  --set 🌻\nPreserve whitespace  "
        store.laneDraft.task = task
        store.laneDraft.model = ModelChoice(model: "sample-large", provider: "lab")
        store.reviewLane()
        let review = try require(store.laneReview)
        try expectTrue(review.summary.contains("inspect") && review.summary.contains("worktree"))
        try expectEqual(review.permissions.mode, "ask")
        try expectEqual(review.hostLabel, "Workshop (workshop)")
        async let duplicate: Void = store.confirmLane(review)
        await store.confirmLane(review)
        await duplicate
        let posts = await transport.requests.filter { $0.httpMethod == "POST" }
        try expectEqual(posts.count, 1)
        let request = try require(posts.first)
        try expectEqual(request.url?.absoluteString, "https://demo.invalid/v1/lane")
        try expectEqual(request.httpBody, review.body)
        try expectEqual(try JSONDecoder().decode([String:String].self, from: review.body),
                        ["host":"workshop","role":"inspect","ref":"42","tier":"review",
                         "model":"sample-large","provider":"lab","prompt":task])
        let target = try require(store.launchedLane)
        try expectEqual(store.unit(target)?.tags?["role"], "inspect")
        try expectTrue(store.directory.sections.contains { $0.lanes.contains { $0.id == target } })
        var list = SessionListState()
        let group = SessionListState.Group.lanes(.host(target.host))
        list.toggle(group)
        list.query = "different session"
        list.revealLane(target)
        try expectTrue(list.expanded(group) && !list.isFiltering)
        try expectEqual(store.laneDraft.task, "")
    }

    func testValidation() async throws {
        let demo = DemoTransport()
        let mode = LockedBox("")
        let transport = RecordingTransport { request in
            switch (request.url?.lastPathComponent, mode.get()) {
            case ("roles", "flags"):
                return reply(request, payload: """
                    {"roles":[{"name":"inspect","kind":"lane","ref":{"type":"text"},"flags":[{"name":"script"}]}]}
                    """, command: "role ls")
            case ("tiers", "missing"): throw URLError(.timedOut)
            case ("status", "disabled"), ("status", "stale"), ("status", "full"):
                let result = try await demo.data(for: request)
                var status = try JSONDecoder().decode(Envelope<StatusData>.self, from: result.data)
                if mode.get() == "stale" { status.data?.hosts?[0].stale_s = 9 }
                if mode.get() == "full" { status.data?.hosts?[0].capacity?.used = 6 }
                if mode.get() == "disabled" { status.mobile_capabilities?.removeAll { $0 == .lane } }
                return HTTPResult(data: try JSONEncoder().encode(status), response: result.response)
            default: return try await demo.data(for: request)
            }
        }
        let store = try await connect(transport)
        func blocked() throws {
            store.reviewLane()
            try expectNil(store.laneReview)
        }
        let stale = LaneOptions(store.laneDraft, catalog: store.launchCatalog, now: Date().timeIntervalSince1970,
                                clock: .now + .seconds(301))
        try expectTrue(stale.problem != nil)
        for role in ["run", "lane", "planner", "missing"] {
            store.laneDraft.role = role
            try blocked()
        }
        store.laneDraft.role = "inspect"
        for value in ["", " ", "-x", "42\n", "abc", String(repeating: "1", count: 257)] {
            store.laneDraft.reference = value
            try blocked()
        }
        store.laneDraft.reference = "42"
        store.laneDraft.tier = "missing"
        try blocked()
        store.laneDraft.tier = "review"
        store.laneDraft.model = ModelChoice(model: "unknown", provider: "")
        try blocked()
        store.laneDraft.model = nil
        store.reviewLane()
        let cancelled = try require(store.laneReview)
        store.cancelLaneReview()
        await store.confirmLane(cancelled)
        store.reviewLane()
        let changed = try require(store.laneReview)
        store.laneDraft.reference = "43"
        await store.confirmLane(changed)
        for failure in ["full", "disabled", "stale", "flags", "missing"] {
            mode.set(failure)
            await store.refresh()
            store.warmLaunchCatalog()
            try await eventually { !store.warmingCatalog }
            try blocked()
        }
        try expectFalse(await transport.requests.contains { $0.httpMethod == "POST" })
    }

    func testLateCompletion() async throws {
        let gate = GatedTransport()
        await gate.hold("lane")
        let demo = DemoTransport()
        let transport = RecordingTransport { request in
            if request.httpMethod == "POST" { _ = try await gate.data(for: request) }
            return try await demo.data(for: request)
        }
        let store = try await connect(transport)
        store.reviewLane()
        let review = try require(store.laneReview)
        let submit = Task { await store.confirmLane(review) }
        await gate.waitFor("lane")
        try expectTrue(store.launchingLane)
        await store.confirmLane(review)
        store.disconnect()
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        try await gate.release("lane")
        await submit.value
        await store.refresh()
        try expectNil(store.launchedLane)
        try expectNil(store.writeStates[.lane])
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 1)
    }

    func testUncertainty() async throws {
        for mode in ["refused", "wrong role", "wrong launch", "timeout"] {
            let demo = DemoTransport()
            let transport = RecordingTransport { request in
                guard request.httpMethod == "POST" else { return try await demo.data(for: request) }
                if mode == "refused" {
                    return reply(request, ok: false, error: #"{"kind":"no_capacity","message":"Host full"}"#)
                }
                let result = try await demo.data(for: request)
                if mode == "timeout" { throw URLError(.timedOut) }
                var envelope = try JSONDecoder().decode(Envelope<LaunchReceipt>.self, from: result.data)
                var unit = try require(envelope.data?.unit)
                if mode == "wrong role" { unit.tags = ["role":"other"] }
                else { unit.launch_id = String(repeating: "b", count: 32) }
                envelope.data = LaunchReceipt(unit: unit)
                return HTTPResult(data: try JSONEncoder().encode(envelope), response: result.response)
            }
            let store = try await connect(transport)
            store.reviewLane()
            let review = try require(store.laneReview)
            await store.confirmLane(review)
            try expectNil(store.launchedLane)
            try expectEqual(store.laneDraft.reference, "42")
            if mode == "refused" {
                try expectEqual(store.writeStates[.lane]?.error?.message, "Host full")
                try expectTrue(store.maySubmit(.lane))
            } else {
                try expectTrue(store.writeStates[.lane]?.isUncertain == true)
                store.reviewLane()
                try expectNil(store.laneReview)
                store.setForeground(false)
                store.setForeground(true)
                try await eventually { store.phase == .online }
                try expectFalse(store.maySubmit(.lane))
            }
            store.disconnect()
            await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
            await store.confirmLane(review)
            await store.refresh()
            try expectNil(store.launchedLane)
            try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 1)
        }
    }
}
