import Foundation
@testable import AirshipMobileCore

@MainActor
final class HistoryTests {
    func testDemo() async throws {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false)
        await store.startDemo()
        let rows = store.history(on: "workshop")
        try expectEqual(rows.count, 4)
        let row = try require(rows.first)
        try expectEqual(row.title, "Garden layout")
        try expectEqual(row.closed?.timeIntervalSince1970, 1740003600)
        try expectEqual(row.started?.timeIntervalSince1970, 1740000000)
        try expectEqual(store.history(on: "workshop", matching: "planner").count, 2)
        try expectEqual(store.history(on: "workshop", matching: "/DEMO"), [row])
        let recent = try require(RecentSession.suggestions(in: store.directory).first { $0.id == row.id })
        try expectEqual(store.destination(for: recent.id), .review(row))
        let live = try require(store.directory.session(named: "review-ui", on: "workshop"))
        try expectEqual(store.destination(for: rows[2]), .chat(live))
        try expectEqual(store.destination(for: .live(live)), .chat(live))
        try expectEqual(rows[3].record.moved_to, "build-box")
        for unavailable in rows.dropFirst() { try expectNil(store.reviewResume(unavailable, name: "other")) }
        try expectTrue(store.resumeIssue(row, name: "planner")?.contains("Name in use") == true)
        try expectNil(store.reviewResume(row, name: "other:planner"))
        await store.loadHistory(on: "workshop")
        try expectEqual(store.history(on: "workshop").count, 5)
        let cancelled = try require(store.reviewResume(row, name: "other"))
        store.cancelResume(cancelled)
        await store.confirmResume(cancelled)
        try expectNil(store.writeStates[row.key])
        let review = try require(store.reviewResume(row, name: "garden"))
        await store.confirmResume(review)
        let target = try require(store.takeResumedThread(review))
        try expectEqual(target.unit, "garden")
        try expectEqual(store.unit(target)?.session_id, "garden-layout")
        await store.confirmResume(review)
        await store.refresh()
        try expectNil(store.takeResumedThread(review))
        try expectEqual(store.destination(for: row), .chat(target))
        let owner = UUID()
        await store.selectUnit(target, owner: owner)
        try expectEqual(store.timelineTarget, target)
        try expectFalse(store.timeline.events.isEmpty)
        store.unselectUnit(target, owner: owner)
        await store.loadOutput(target)
        try expectTrue(store.outputs[target]?.lines?.isEmpty == false)
        try expectNil(store.reviewResume(row, name: "copy"))
        await store.setDemoOffline(true)
        try expectNil(store.reviewResume(row, name: "offline"))
        await store.startDemo()
        try expectNil(store.reviewResume(row, name: "stale"))
    }

    func testStale() async throws {
        let record = #"{"id":"h-123456abcdef","name":"one","resumable":true,"session_id":"s"}"#
        let state = LockedBox(record)
        let groups = LockedBox("[]")
        let online = LockedBox(true)
        let destinationOnline = LockedBox(true)
        let records = LockedBox("[]")
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status":
                return reply(request, payload: """
                {"hosts":[{"id":"workshop","reachable":\(online.get()),"units":[],"history":[\(state.get())]},
                {"id":"studio","reachable":\(destinationOnline.get()),"units":[{"name":"one","session_id":"s"}]}]}
                """, groups: groups.get())
            case "history": return reply(request, payload: #"{"records":\#(records.get())}"#, command: "history ls")
            default: return statusReply(request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        let row = try require(store.history(on: "workshop").first)
        try expectNil(store.reviewResume(row, name: "one"))
        await store.loadHistory(on: "workshop")
        try expectFalse(await transport.requests.contains { $0.url?.lastPathComponent == "history" })
        groups.set(#"["history-read","history-resume"]"#)
        await store.refresh()
        for next in ["", record.replacingOccurrences(of: "true", with: "false"), record + "," + record,
                     record.replacingOccurrences(of: "true", with: #"true,"delivery_unsettled":true"#)] {
            let review = try require(store.reviewResume(row, name: "one"))
            state.set(next)
            await store.refresh()
            try expectNil(store.reviewResume(row, name: "one"))
            state.set(record)
            await store.refresh()
            await store.confirmResume(review)
            try expectEqual(store.writeStates[row.key]?.error?.kind, .invalidInput)
        }
        state.set(record.replacingOccurrences(of: "true", with: #"false,"moved_to":"studio""#))
        await store.refresh()
        try expectEqual(store.destination(for: row.id), .chat(try UnitReference(host: "studio", unit: "one")))
        destinationOnline.set(false)
        await store.refresh()
        try expectEqual(store.destination(for: row.id), .unavailable("Moved to studio. Check the destination host."))
        state.set(record.replacingOccurrences(of: "true", with: #"false,"moved_to":"absent""#))
        await store.refresh()
        try expectEqual(store.destination(for: row.id), .unavailable("Moved to absent. Check the destination host."))
        state.set(record)
        online.set(false)
        await store.refresh()
        try expectNil(store.reviewResume(row, name: "one"))
        online.set(true)
        await store.refresh()
        let previous = try require(store.reviewResume(row, name: "one"))
        await store.loadHistory(on: "workshop")
        try expectTrue(store.history(on: "workshop").isEmpty)
        await store.confirmResume(previous)
        try expectEqual(store.writeStates[row.key]?.error?.kind, .invalidInput)
        if case .unavailable = store.destination(for: row.id) {} else { try fail("Missing record was actionable") }
        let tooMany = (0...100).map { #"{"id":"record-\#($0)"}"# }.joined(separator: ",")
        for invalid in [#"[{"id":"missing","host":"studio"}]"#, "[" + tooMany + "]"] {
            records.set(invalid)
            await store.loadHistory(on: "workshop")
            try expectEqual(store.historyError(on: "workshop")?.kind, .invalidResponse)
        }
        try expectFalse(await transport.requests.contains { $0.httpMethod == "POST" })
        try expectEqual(await transport.requests.last?.url?.query, "host=workshop")
    }

    func testExpiredReview() async throws {
        let demo = DemoTransport()
        let transport = RecordingTransport { request in try await demo.data(for: request) }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        let row = try require(store.history(on: "workshop").first)
        let review = try require(store.reviewResume(row, name: "garden"))
        await store.confirmResume(review, at: .now + .seconds(301))
        let issue = try require(store.writeStates[row.key]?.error)
        try expectEqual(issue.kind, .invalidInput)
        try expectEqual(issue.message, "Review expired or history changed. Review again.")
        try expectFalse(await transport.requests.contains { $0.httpMethod == "POST" })
        _ = try require(store.reviewResume(row, name: "garden"))
    }

    func testExitedResume() async throws {
        let first = #"{"id":"h-123456abcdef","name":"one","resumable":true,"session_id":"s"}"#
        let latest = #"{"id":"h-123456abcdee","name":"two","resumable":true,"session_id":"s"}"#
        let archive = LockedBox(first)
        let online = LockedBox(true)
        let transport = RecordingTransport { request in
            switch request.url?.path {
            case "/v1/status":
                return reply(request, payload: """
                {"hosts":[{"id":"workshop","reachable":\(online.get()),"units":[],"history":[\(archive.get())]}]}
                """, groups: #"["history-resume"]"#)
            case "/v1/history/resume":
                online.set(false)
                return reply(request, payload: """
                {"unit":{"unit_id":"u-0123456789abcdef0123456789abcdef","session_id":"s","name":"two"}}
                """, command: "history resume")
            default: return statusReply(request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        let row = try require(store.history(on: "workshop").first)
        let review = try require(store.reviewResume(row, name: "two"))
        await store.confirmResume(review)
        try expectEqual(store.writeStates[row.key], .succeeded("Resumed two"))
        try expectNil(store.takeResumedThread(review))
        archive.set(latest + "," + first)
        online.set(true)
        await store.refresh()
        try expectNil(store.writeStates[row.key])
        try expectNil(store.takeResumedThread(review))
        let rows = store.history(on: "workshop")
        try expectEqual(rows.count, 2)
        for row in rows { try expectNil(store.resumeIssue(row, name: "two")) }
    }

    func testLateReplies() async throws {
        let gate = GatedTransport()
        let demo = DemoTransport()
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status":
                let original = try await demo.data(for: request)
                var envelope = try JSONDecoder().decode(Envelope<StatusData>.self, from: original.data)
                envelope.data?.hosts?.append(HostStatus(id: "studio", reachable: true, units: []))
                return HTTPResult(data: try JSONEncoder().encode(envelope), response: original.response)
            case "history" where request.url?.query == "host=studio":
                return reply(request, payload: #"{"records":[]}"#, command: "history ls", host: "studio")
            case "history", "resume":
                _ = try await gate.data(for: request)
                return try await demo.data(for: request)
            default: return try await demo.data(for: request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        await gate.hold("history")
        let old = Task { await store.loadHistory(on: "workshop") }
        await gate.waitFor("history")
        await store.loadHistory(on: "studio")
        try await gate.release("history")
        await old.value
        try expectEqual(store.historyPage?.host, "studio")
        try expectEqual(store.history(on: "workshop").count, 4)
        let row = try require(store.history(on: "workshop").first)
        let review = try require(store.reviewResume(row, name: "other"))
        await gate.hold("resume")
        let launch = Task { await store.confirmResume(review) }
        await gate.waitFor("resume")
        store.cancelResume(review)
        try await gate.release("resume")
        await launch.value
        try expectNil(store.takeResumedThread(review))
        guard case .chat = store.destination(for: row) else { try fail("Dismissal lost the launched session") }
    }

    func testReceipts() async throws {
        let demo = DemoTransport()
        let mode = LockedBox("conflict")
        let transport = RecordingTransport { request in
            guard request.url?.path == "/v1/history/resume" else { return try await demo.data(for: request) }
            switch mode.get() {
            case "conflict":
                return reply(request, ok: false, error: #"{"kind":"refused","code":"already_exists","message":"Name in use"}"#,
                             command: "history resume")
            case "accepted":
                return reply(request, ok: false, error: #"{"kind":"refused","details":{"operation_id":"op-example"}}"#,
                             command: "history resume")
            case "wrong":
                return reply(request, payload: #"{"unit":{"unit_id":"u-wrong","session_id":"another","name":"new"}}"#, command: "history resume")
            default:
                _ = try await demo.data(for: request)
                throw URLError(.networkConnectionLost)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        let row = try require(store.history(on: "workshop").first)
        let review = try require(store.reviewResume(row, name: "other"))
        await store.confirmResume(review)
        try expectEqual(store.writeStates[row.key]?.error?.code, "already_exists")
        let first = try require(await transport.requests.first { $0.httpMethod == "POST" })
        try expectEqual(try JSONDecoder().decode([String:String].self, from: require(first.httpBody)),
                        ["host":"workshop", "id":row.record.id, "name":"other"])
        for failure in ["accepted", "wrong", "lost"] {
            mode.set(failure)
            let choice = try require(store.reviewResume(row, name: "new"))
            async let duplicate: Void = store.confirmResume(choice)
            await store.confirmResume(choice)
            await duplicate
            try expectNil(store.takeResumedThread(choice))
            try expectTrue(store.writeStates[row.key]?.isUncertain == true)
            try expectNil(store.reviewResume(row, name: "again"))
            store.acknowledgeUncertain(row.key)
        }
        guard case .chat(let unit) = store.destination(for: row) else { try fail("Expected an open session") }
        try expectEqual(unit.unit, "new")
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 4)
    }
}
