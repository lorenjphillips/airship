import Foundation
@testable import AirshipMobileCore

@MainActor
struct SessionDirectoryTests {
    private func directory(_ json: String) throws -> SessionDirectory {
        let data = try JSONDecoder().decode(StatusData.self, from: Data(json.utf8))
        return SessionDirectory(data.hosts ?? [])
    }

    func testHierarchy() throws {
        let directory = try directory(#"""
        {"hosts":[{"id":"box-a","reachable":true,"units":[
          {"name":"check-ui","parent":"box-a:u-task"},
          {"name":"task","unit_id":"u-task","parent":"u-main","role":"lane"},
          {"name":"loop-b","parent":"loop-a","role":"lane","title":"Maintenance"},
          {"name":"remote","parent":"box-b:u-main","role":"lane"},
          {"name":"unowned","parent":"agent","role":"lane"},
          {"name":"child","parent":"box-a:unowned"},
          {"name":"main","unit_id":"u-main","role":"orchestrator","parent":"agent","title":"Fresh design"},
          {"name":"agent","title":"  ","reason":"","last_message":"Ready"},
          {"name":"self","parent":"self","role":"lane"},
          {"name":"lost","parent":"missing","role":"lane","title":"Before maintenance"},
          {"name":"loop-a","parent":"loop-b","role":"lane","title":"Maintenance"}
        ]},{"id":"box-b","units":[{"name":"main","unit_id":"u-main","role":"orchestrator"}]}]}
        """#)
        let section = try require(directory.sections.first)
        try expectEqual(section.sessions.map(\.id.unit), ["main", "task", "check-ui", "agent"])
        try expectEqual(section.sessions.map(\.depth), [0, 1, 2, 0])
        try expectEqual(section.sessions.map(\.childCount), [1, 1, 0, 0])
        try expectEqual(section.lanes.map(\.id.unit), ["lost", "loop-a", "loop-b", "remote", "self", "unowned", "child"])
        try expectEqual(section.lanes.map(\.depth), [0, 0, 0, 0, 0, 0, 1])
        try expectEqual(section.sessions.first?.unit.visibleTitle, "Fresh design")
        try expectEqual(section.sessions.first?.unit.subtitle(on: "box-a"), "Orchestrator · main · box-a")
        try expectEqual(section.sessions.last?.unit.visibleTitle, "agent")
        try expectEqual(section.sessions.last?.unit.subtitle(on: nil), "Session")
        try expectEqual(section.sessions.last?.unit.summary, "Ready")
        try expectEqual(section.sessions.first?.id.id, "box-a:u-main")
        try expectEqual(directory.sections.last?.sessions.first?.id.id, "box-b:u-main")
    }

    func testInvalidRowsAreReadOnly() throws {
        let directory = try directory(#"""
        {"hosts":[{"id":"box-a","reachable":true,"units":[
          {"name":"a","unit_id":"u-same"},{"name":"b","unit_id":"u-same"},
          {"name":"c","unit_id":"bad:%2"},{"name":"d","host":"box-b"},
          {"name":"e","id":"box-b:e"},{"name":"f","unit_id":"g"},{"name":"g"},
          {"name":"ambiguous-job","title":"Review deployment","role":"lane","runtime":"stub","reason":"Pending approval","activity":"needs_you"},
          {"name":"ambiguous-job","title":"Check tests"},
          {"id":"box-a:valid","title":42,"future":true}
        ]},{"id":"box-b","units":[{"name":"one"}]},{"id":"box-b","units":[{"name":"two"}]}]}
        """#)
        let section = try require(directory.sections.first)
        try expectEqual(section.unavailable.count, 9)
        try expectEqual(section.sessions.map(\.unit.visibleTitle), ["valid"])
        try expectTrue(directory.blocked.isEmpty)
        try expectNil(directory.host("box-b"))
        try expectNil(directory.unit(UnitReference(host: "box-b", unit: "one")))
        try expectEqual(Set(directory.sections.map(\.id)).count, 3)
        var state = SessionListState()
        for query in ["REVIEW DEPLOYMENT", "LANE", "STUB", "PENDING APPROVAL"] {
            state.query = query
            try expectEqual(state.sections(in: directory).flatMap(\.unavailable).map(\.visibleTitle), ["Review deployment"])
        }
        state.query = "AMBIGUOUS-JOB"
        try expectEqual(state.sections(in: directory).flatMap(\.unavailable).map(\.visibleTitle), ["Review deployment", "Check tests"])
    }

    func testDisclosureAndSearch() async throws {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false)
        await store.startDemo()
        let directory = store.directory
        let first = try require(directory.sections.first)
        let second = try require(directory.sections.last)
        let root = try require(first.sessions.first).id
        let child = try require(first.sessions.last).id
        var state = SessionListState()
        state.toggle(.session(root))
        state.toggle(.lanes(second.id))
        try expectEqual(state.visible(first.sessions).map(\.id), [root])
        state.query = "  REVIEW-ui "
        let filtered = state.sections(in: directory)
        try expectEqual(filtered.count, 1)
        try expectEqual(state.visible(try require(filtered.first).sessions).map(\.id.unit), ["planner", "build-search", "review-ui"])
        state.toggle(.session(root))
        state.toggle(.lanes(second.id))
        try expectTrue(state.expanded(.lanes(second.id)))
        state.query = "Experience"
        try expectEqual(state.sections(in: directory).first?.sessions.map(\.id), [root])
        state.query = "BUILD BOX"
        try expectEqual(state.sections(in: directory).first?.lanes.map(\.id.unit), ["build-docs"])
        state.query = "no matches"
        try expectTrue(state.sections(in: directory).isEmpty)
        state.query = " "
        try expectFalse(state.expanded(.lanes(second.id)))
        try expectEqual(state.visible(first.sessions).map(\.id), [root])
        try expectEqual(directory.blocked.map(\.id), [child])
        try expectEqual(store.needsCount, 4)
        let task = try require(first.sessions.first { $0.id.unit == "build-search" })
        state.toggle(.session(task.id))
        state.query = "no matches"
        state.reveal(child, in: directory)
        try expectFalse(state.isFiltering)
        try expectTrue(state.visible(first.sessions).contains { $0.id == child })
        try expectFalse(state.expanded(.lanes(second.id)))
        state.toggle(.session(root))
        state.reveal(try require(second.lanes.first).id, in: directory)
        try expectTrue(state.expanded(.lanes(second.id)))
        try expectFalse(state.expanded(.session(root)))
        let conversation = try require(store.conversation(for: task.id))
        try expectFalse(store.canSend(task.id))
        store.takeOver(conversation)
        try expectTrue(await store.send(to: conversation, text: "Please continue"))
        await store.loadOutput(task.id)
        try expectTrue(store.outputs[task.id]?.lines?.contains("> Please continue") == true)
        store.disconnect()
        state.reconcile(with: store.directory)
        try expectTrue(state.expanded(.session(root)))
        try expectEqual(store.needsCount, 0)
    }

    func testStableRouting() async throws {
        let snapshot = LockedBox(#"{"hosts":[{"id":"box-a","reachable":true,"units":[{"name":"old","unit_id":"u-first"}]}]}"#)
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status": return reply(request, payload: snapshot.get())
            case "peek": return reply(request, payload: #"{"host":"box-a","unit":"u-first","lines":["Hello"]}"#)
            case "send": return reply(request, payload: #"{"host":"box-a","unit":"renamed","result":"queued"}"#)
            default: return statusReply(request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "demo-only")
        let original = try require(store.directory.sections.first?.sessions.first?.id)
        let submitted = try require(store.conversation(for: original))
        store.setDraft("Keep this", for: .send(submitted))
        snapshot.set(#"{"hosts":[{"id":"box-a","reachable":true,"units":[{"name":"renamed","unit_id":"u-first","blocked":{"kind":"question"}}]}]}"#)
        await store.refresh()
        let renamed = try require(store.directory.blocked.first?.id)
        let current = try require(store.conversation(for: renamed))
        try expectEqual(store.unit(original)?.displayName, "renamed")
        try expectEqual(store.draft(for: .send(current)), "Keep this")
        await store.loadOutput(original)
        try expectEqual(store.outputs[renamed]?.lines, ["Hello"])
        try expectTrue(await store.send(to: submitted, text: "Send once"))
        try expectEqual(store.writeStates[.send(current)], .succeeded("Queued"))
        snapshot.set(#"{"hosts":[{"id":"box-a","reachable":true,"units":[{"name":"renamed","unit_id":"u-next"}]}]}"#)
        await store.refresh()
        let replacement = try require(store.directory.sections.first?.sessions.first?.id)
        try expectEqual(store.draft(for: .send(try require(store.conversation(for: replacement)))), "")
        try expectNil(store.outputs[replacement])
        try expectFalse(await store.send(to: submitted, text: "Keep this"))
        await store.loadOutput(replacement)
        try expectNil(store.outputs[replacement])
        try expectEqual(store.outputErrors[replacement]?.kind, .invalidResponse)
        let requests = await transport.requests
        try expectEqual(requests.first { $0.url?.lastPathComponent == "peek" }?.url?.query, "target=box-a%3Au-first")
        let posts = requests.filter { $0.httpMethod == "POST" }
        try expectEqual(posts.count, 1)
        let body = try JSONDecoder().decode([String: String].self, from: require(posts.first?.httpBody))
        try expectEqual(body, ["target": "box-a:u-first", "text": "Send once"])
    }

    func testStableReceiptValidation() async throws {
        let target = try UnitReference(host: "box-a", unit: "task", unitID: "u-task")
        for payload in [
            #"{"result":"sent"}"#,
            #"{"unit":"other","result":"sent"}"#,
            #"{"host":"box-b","unit":"u-task","result":"queued"}"#,
            #"{"unit":"box-b:task","result":"queued"}"#
        ] {
            let transport = RecordingTransport { reply($0, payload: payload) }
            let client = try ClientTests().client(transport)
            do {
                _ = try await client.send(to: target, text: "One request")
                try fail("Expected an unconfirmed write")
            } catch let error as MobileError {
                try expectTrue(error.isUncertain)
            }
            try expectEqual(await transport.requests.count, 1)
        }
    }

    func testFailedHostKeepsTree() async throws {
        let failed = LockedBox(false)
        let transport = RecordingTransport { request in
            guard request.url?.lastPathComponent == "status" else { return statusReply(request) }
            if failed.get() {
                return reply(request, payload: #"{"hosts":[{"id":"box-a","reachable":true}]}"#,
                             ok: false, error: #"{"kind":"partial","message":"Try later","details":{"hosts":{"box-a":{"code":"version_skew"}}}}"#)
            }
            return reply(request, payload: #"{"hosts":[{"id":"box-a","reachable":true,"units":[{"name":"owner","role":"orchestrator"},{"name":"task","role":"lane","runtime":"stub","parent":"owner"}]}]}"#)
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "demo-only")
        let child = try require(store.directory.sections.first?.sessions.last?.id)
        store.takeOver(try require(store.conversation(for: child)))
        try expectTrue(store.canSend(child))
        failed.set(true)
        await store.refresh()
        try expectEqual(store.directory.sections.first?.sessions.map(\.depth), [0, 1])
        try expectFalse(store.canSend(child))
        try expectTrue(store.host(child.host)?.isReachable == true)
    }
}
