import Foundation
@testable import AirshipMobileCore

@MainActor
final class CompanionTests {
    private let origin = "https://controller.example"
    private let token = "fixture-secret"

    func testCapabilities() async throws {
        let groups = LockedBox<String?>(#"["transcript","future",7,null,"transcript","dialog-read"]"#)
        let offline = LockedBox(false)
        let first = RecordingTransport { request in
            if offline.get() { throw URLError(.timedOut) }
            guard request.url?.lastPathComponent == "status" else {
                return reply(request, payload: decisionsFixture, groups: #"["dialog-reply"]"#)
            }
            return reply(request, payload: statusFixture, groups: groups.get())
        }
        let legacy = GatedTransport()
        let factory = TransportQueue([first, legacy])
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { factory.next() })
        await store.connect(serverURL: origin, token: token)
        try expectEqual(store.capabilities, [.transcript, .dialogRead])
        try expectEqual(store.availability(of: .dialogReply), .unsupported)
        try expectEqual(store.availability(of: .dialogRead, on: "workshop"), .available)
        offline.set(true)
        await store.refresh()
        try expectEqual(store.availability(of: .dialogRead), .stale)
        let target = try UnitReference(host: "workshop", unit: "planner")
        await store.loadOutput(target)
        try expectEqual(store.outputErrors[target]?.kind, .offline)
        offline.set(false)
        for value in [nil, "{}", "null", #"["future"]"#, "[]"] {
            groups.set(value)
            await store.refresh()
            try expectEqual(store.availability(of: .transcript), .unsupported)
            try expectTrue(store.capabilities.isEmpty)
            try expectEqual(store.phase, .online)
        }
        groups.set(#"["conversation-send"]"#)
        await store.refresh()
        try expectEqual(store.capabilities, [.conversationSend])
        await legacy.hold("status")
        let replacement = Task { await store.connect(serverURL: "https://other.example", token: "other-secret") }
        await legacy.waitFor("status")
        try expectTrue(store.capabilities.isEmpty)
        try expectEqual(store.availability(of: .conversationSend), .loading)
        try await legacy.release("status")
        await replacement.value
        try expectEqual(store.availability(of: .conversationSend), .unsupported)
        try expectTrue(store.canSend(try UnitReference(host: "workshop", unit: "planner")))
        store.disconnect()
    }

    func testPartialRedaction() async throws {
        let transport = RecordingTransport { request in
            let failure = #"{"code":"fixture-secret","message":"No fixture-secret","hint":"Check fixture-secret"}"#
            let partial = #"{"kind":"partial","message":"fixture-secret","details":{"inspect":"fixture-secret","hosts":{"box-b":\#(failure)}}}"#
            if request.url?.lastPathComponent == "status" {
                return reply(request, payload: #"{"hosts":[{"id":"workshop","reachable":true},{"id":"box-b","error":\#(failure),"units":[{"name":"planner"}]}]}"#,
                             ok: false, error: partial, groups: #"["transcript"]"#, warnings: "[\(failure)]")
            }
            return reply(request, payload: decisionsFixture, ok: false, error: partial)
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: origin, token: token)
        try expectEqual(store.availability(of: .transcript, on: "box-b"), .stale)
        try expectEqual(store.availability(of: .transcript, on: "workshop"), .available)
        let unavailable = try UnitReference(host: "box-b", unit: "planner")
        await store.loadOutput(unavailable)
        try expectEqual(store.outputErrors[unavailable]?.kind, .offline)
        try expectFalse(await transport.requests.contains { $0.url?.lastPathComponent == "peek" })
        try expectEqual(store.host("box-b")?.error?.message, "No <redacted>")
        try expectEqual(store.inboxIssue(on: "box-b")?.code, "<redacted>")
        try expectEqual(store.inboxIssue(on: "box-b")?.hint, "Check <redacted>")
        try expectEqual(store.decisions.count, 1)
        try expectFalse(store.notices.joined().contains(token))
        try expectTrue(store.notices.contains("No <redacted>"))
        store.disconnect()
    }

    func testValidationAndReplay() async throws {
        for payload in ["{}", "null", #"{"hosts":"bad"}"#] {
            let transport = RecordingTransport { reply($0, payload: payload, groups: #"["transcript"]"#) }
            do {
                _ = try await ClientTests().client(transport).status()
                try fail("Missing host list was accepted")
            } catch let issue as MobileError { try expectEqual(issue.kind, .invalidResponse) }
        }
        let unit = try UnitReference(host: "workshop", unit: "planner")
        let decision = try DecisionReference(host: "workshop", decisionID: "d-123456abcdef")
        let first = RecordingTransport { request in
            guard request.httpMethod == "POST" else { return statusReply(request) }
            return reply(request, payload: #"{"result":"queued"}"#, error: #"{"kind":"unreachable"}"#)
        }
        let resumed = GatedTransport()
        let factory = TransportQueue([first, resumed])
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { factory.next() })
        await store.connect(serverURL: origin, token: token)
        let conversation = try require(store.conversation(for: unit))
        try expectFalse(await store.send(to: conversation, text: "Once"))
        try expectTrue(store.writeStates[.send(conversation)]?.isUncertain == true)
        store.setForeground(false)
        try expectFalse(await store.answer(decision, text: "Paused"))
        try expectFalse(await store.send(to: conversation, text: "Paused"))
        try expectEqual(await first.requests.filter { $0.httpMethod == "POST" }.count, 1)
        await resumed.hold("status")
        store.setForeground(true)
        await resumed.waitFor("status")
        try expectEqual(store.availability(of: .transcript), .loading)
        await store.loadOutput(unit)
        try expectEqual(store.outputErrors[unit]?.kind, .offline)
        try expectFalse(await resumed.requests.contains { $0.url?.lastPathComponent == "peek" })
        try await resumed.release("status")
        try await eventually { store.phase == .online }
        try expectNil(store.outputErrors[unit])
        try expectFalse(await store.send(to: conversation, text: "Once"))
        try expectTrue(await resumed.requests.allSatisfy { $0.httpMethod == "GET" })
        store.disconnect()
    }

    func testIndependentReads() async throws {
        let gate = GatedTransport()
        await gate.hold("peek")
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status":
                let hosts = #"{"hosts":[{"id":"workshop","reachable":true,"units":[{"name":"planner"}]},{"id":"box-b","reachable":true,"units":[{"name":"planner"}]}]}"#
                return reply(request, payload: hosts)
            case "peek" where request.url?.query == "target=workshop%3Aplanner":
                return try await gate.data(for: request)
            default: return statusReply(request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: origin, token: token)
        let first = try UnitReference(host: "workshop", unit: "planner")
        let second = try UnitReference(host: "box-b", unit: "planner")
        try expectEqual(store.outputAvailability(first), .idle)
        let selection = Task { await store.selectUnit(first, owner: UUID()) }
        await gate.waitFor("peek")
        try expectEqual(store.outputAvailability(first), .loading)
        let joined = LockedBox(false)
        let duplicate = Task {
            joined.set(true)
            await store.loadOutput(first)
        }
        try await eventually { joined.get() }
        await store.loadOutput(second)
        try expectEqual(store.outputAvailability(second), .available)
        await store.refresh()
        try expectFalse(store.isRefreshing)
        try expectEqual(store.loadingOutputs, [first])
        try expectEqual(await transport.requests.filter { $0.url?.lastPathComponent == "peek" }.count, 2)
        duplicate.cancel()
        await duplicate.value
        try expectEqual(store.loadingOutputs, [first])
        try await gate.release("peek", payload: #"{"lines":["First host"]}"#)
        await selection.value
        try expectEqual(store.outputs[first]?.lines, ["First host"])
        try expectEqual(store.outputs[second]?.lines, ["Recent output"])

        await gate.hold("peek")
        await store.refresh()
        await gate.waitFor("peek")
        joined.set(false)
        let manual = Task {
            joined.set(true)
            await store.loadOutput(first)
        }
        try await eventually { joined.get() }
        manual.cancel()
        await manual.value
        try expectEqual(store.loadingOutputs, [first])
        try await gate.release("peek", payload: #"{"lines":["Polled"]}"#)
        try await eventually { store.outputs[first]?.lines == ["Polled"] }
        store.disconnect()
    }

    func testReadBounds() async throws {
        let reads = ReadCoordinator<String, String>()
        var completed: [String] = []
        let first = try require(reads.start(host: "box-a", kind: "output", request: "one") { completed.append("one") })
        let same = reads.start(host: "box-a", kind: "output", request: "one") { completed.append("duplicate") }
        try expectEqual(first, same)
        let other = try require(reads.start(host: "box-a", kind: "details", request: "two") { completed.append("two") })
        try expectNil(reads.start(host: "box-b", kind: "output", request: "three") { completed.append("three") })
        let latest = try require(reads.start(host: "box-a", kind: "output", request: "four") { completed.append("four") })
        try expectEqual(reads.loading, ["two", "four"])
        await reads.wait(for: latest)
        await reads.wait(for: other)
        try expectEqual(completed.sorted(), ["four", "two"])
        try expectTrue(reads.loading.isEmpty)
    }

    func testOutputRetention() async throws {
        let failing = LockedBox(false)
        let left = GatedTransport(), right = GatedTransport()
        let transport = RecordingTransport { request in
            if request.url?.lastPathComponent == "status" {
                let units = (0..<9).map { #"{"name":"unit-\#($0)"}"# }.joined(separator: ",")
                let hosts = ["workshop", "box-b", "box-c"].map {
                    #"{"id":"\#($0)","reachable":true,"units":[\#(units)]}"#
                }.joined(separator: ",")
                return reply(request, payload: #"{"hosts":[\#(hosts)]}"#)
            }
            if failing.get() { throw URLError(.timedOut) }
            if request.url?.query?.contains("box-b") == true { return try await right.data(for: request) }
            return try await left.data(for: request)
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: origin, token: token)
        let units = try (0..<9).map { try UnitReference(host: "workshop", unit: "unit-\($0)") }
        for unit in units { await store.loadOutput(unit) }
        try expectEqual(store.outputs.count, 8)
        try expectNil(store.outputs[units[0]])
        await left.hold("peek")
        await right.hold("peek")
        let other = try UnitReference(host: "box-b", unit: "unit-1")
        let refused = try UnitReference(host: "box-c", unit: "unit-1")
        let first = Task { await store.loadOutput(units[1]) }
        let second = Task { await store.loadOutput(other) }
        await left.waitFor("peek")
        await right.waitFor("peek")
        let retained = store.outputs
        await store.selectUnit(refused, owner: UUID())
        try expectEqual(store.outputErrors[refused]?.kind, .server)
        await store.refresh()
        try expectNil(store.outputErrors[refused])
        await store.loadOutput(refused)
        try expectEqual(store.outputs, retained)
        try expectEqual(store.outputErrors[refused]?.kind, .server)
        try await left.release("peek")
        await first.value
        try expectNil(store.outputErrors[refused])
        try await right.release("peek")
        await second.value
        failing.set(true)
        await store.loadOutput(units[8])
        try expectEqual(store.outputs[units[8]]?.lines, ["Recent output"])
        try expectEqual(store.outputAvailability(units[8]), .stale)
        store.disconnect()
        try expectTrue(store.outputs.isEmpty)
    }
}
