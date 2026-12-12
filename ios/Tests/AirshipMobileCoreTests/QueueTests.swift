import Foundation
@testable import AirshipMobileCore

private let unitID = "u-0123456789abcdef0123456789abcdef"
private let queueFixture = """
{"unit":"planner","revision":7,"messages":[
 {"id":"first","status":"pending","conversation_revision":2,"text":"First","attachments":[]},
 {"id":"old","status":"pending","conversation_revision":1,"text":"Kept","attachments":[]},
 {"id":"last","status":"pending","conversation_revision":2,"text":"Last","attachments":[{"name":"notes"}]},
 {"id":"uncertain","status":"delivery_unknown","conversation_revision":2,"text":"Review"},
 {"id":"sent","status":"delivered","conversation_revision":2,"text":"Done"}
]}
"""

private func queueStatus(_ queue: String) -> String {
    """
    {"hosts":[{"id":"workshop","reachable":true,"units":[{"name":"planner","activity":"working",
     "unit_id":"\(unitID)","launch_id":"abcdef0123456789abcdef0123456789","conversation_revision":2,
     "queue":\(queue)}]}]}
    """
}

@MainActor
final class QueueTests {
    let snapshot = LockedBox(queueFixture)
    let groups = LockedBox<String?>(#"["queue-write"]"#)
    let poll = GatedTransport()

    func connect(_ write: @escaping @Sendable (URLRequest) async throws -> HTTPResult) async -> (MobileStore, RecordingTransport) {
        let transport = RecordingTransport { [snapshot, groups, poll] request in
            if request.httpMethod == "POST" { return try await write(request) }
            if request.url?.lastPathComponent == "status" {
                let status = queueStatus(snapshot.get())
                _ = try await poll.data(for: request)
                return reply(request, payload: status, groups: groups.get())
            }
            return statusReply(request)
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        return (store, transport)
    }

    func testRestrictions() async throws {
        let target = try UnitReference(host: "workshop", unit: "planner", unitID: unitID)
        let (store, transport) = await connect { _ in throw CheckFailure("Unexpected write") }
        let rows = store.queue(for: target)
        try expectEqual(rows.count, 5)
        try expectTrue(rows[0].canEdit && rows[0].canMoveLater)
        try expectFalse(rows[0].canMoveEarlier)
        try expectTrue(rows[1].label.contains("Kept") && rows[1].canRemove)
        try expectTrue(rows[2].hasAttachments && rows[2].canMoveEarlier)
        try expectTrue(rows[3].uncertain && rows[3].canRemove)
        try expectEqual(rows[4].label, "Delivered")
        for row in rows.dropFirst() {
            try expectFalse(row.canEdit)
            try expectFalse(await store.changeQueue(row, .edit("Replacement")))
        }
        for row in rows { try expectFalse(await store.changeQueue(row, .cancel)) }
        try expectFalse(await store.changeQueue(rows[4], .cancel, confirmed: true))
        for text in ["First", " ", "\0", String(repeating: "λ", count: 8193), String(repeating: "\n", count: 16383) + "a"] {
            try expectFalse(store.canSave(rows[0], text: text))
            try expectFalse(await store.changeQueue(rows[0], .edit(text)))
        }
        snapshot.set(queueFixture.replacingOccurrences(of: "delivered", with: "delivering"))
        await store.refresh()
        let busy = store.queue(for: target)
        try expectEqual(busy[4].label, "Delivering")
        try expectFalse(busy[4].canRemove || busy[4].canEdit || busy[0].canMoveLater)
        try expectFalse(await store.changeQueue(busy[0], .later))
        try expectFalse(await store.changeQueue(busy[4], .cancel, confirmed: true))
        for invalid in [
            queueFixture.replacingOccurrences(of: "planner", with: "wrong"),
            queueFixture.replacingOccurrences(of: "last", with: "first"),
            queueFixture.replacingOccurrences(of: #""revision":7,"#, with: ""),
            queueFixture.replacingOccurrences(of: #""id":"first","#, with: "")
        ] {
            snapshot.set(invalid)
            await store.refresh()
            let row = try require(store.queue(for: target).first)
            try expectEqual(row.text, "First")
            try expectFalse(row.canRemove || row.canEdit || row.canMoveLater)
        }
        groups.set(nil)
        snapshot.set(queueFixture)
        await store.refresh()
        try expectEqual(store.queue(for: target).count, 5)
        try expectFalse(await store.changeQueue(rows[0], .edit("Unsupported")))
        try expectFalse(await transport.requests.contains { $0.httpMethod == "POST" })
    }

    func testConflictAndBusy() async throws {
        let target = try UnitReference(host: "workshop", unit: "planner", unitID: unitID)
        let gate = GatedTransport()
        await gate.hold("edit")
        let (store, transport) = await connect { [snapshot] request in
            _ = try await gate.data(for: request)
            snapshot.set(queueFixture.replacingOccurrences(of: ":7,", with: ":8,")
                .replacingOccurrences(of: "pending", with: "delivering"))
            return reply(request, payload: "null", ok: false,
                         error: #"{"kind":"not_ready","code":"queue_changed","message":"Queue changed"}"#, command: "queue edit")
        }
        let row = try require(store.queue(for: target).first)
        let exact = "  --edit e\u{301}\n "
        store.setDraft("Unsent", for: .send(row.conversation))
        let action = Task { await store.changeQueue(row, .edit(exact)) }
        await gate.waitFor("edit")
        try expectTrue(store.isWriting)
        try expectFalse(await store.changeQueue(row, .edit(exact)))
        try expectFalse(await store.changeQueue(row, .cancel, confirmed: true))
        try expectFalse(await store.send(to: row.conversation, text: "Unsent"))
        try await gate.release("edit")
        try expectFalse(await action.value)
        try expectEqual(store.writeStates[.queue(target)]?.error?.code, "queue_changed")
        try expectEqual(store.draft(for: .send(row.conversation)), "Unsent")
        try expectEqual(store.queue(for: target).first?.label, "Delivering")
        try expectFalse(store.canSave(row, text: exact))
        try expectFalse(await store.changeQueue(row, .edit(exact)))
        let posts = await transport.requests.filter { $0.httpMethod == "POST" }
        try expectEqual(posts.count, 1)
        try expectEqual(posts[0].url?.path, "/v1/queue/edit")
        let body = try JSONDecoder().decode([String:String].self, from: require(posts[0].httpBody))
        try expectEqual(body, ["target":target.id,"revision":"7","message_id":"first","text":exact])
        try expectEqual(Data(try require(body["text"]).utf8), Data(exact.utf8))
    }

    func testOlderPoll() async throws {
        let target = try UnitReference(host: "workshop", unit: "planner", unitID: unitID)
        let (store, transport) = await connect { [snapshot] request in
            snapshot.set(queueFixture.replacingOccurrences(of: ":7,", with: ":8,"))
            return reply(request, payload: "null", ok: false,
                         error: #"{"kind":"not_ready","code":"queue_changed"}"#, command: "queue cancel")
        }
        let row = try require(store.queue(for: target).first)
        await poll.hold("status")
        let refresh = Task { await store.refresh() }
        await poll.waitFor("status")
        try expectFalse(await store.changeQueue(row, .cancel, confirmed: true))
        try expectFalse(store.queue(for: target).contains(where: \.canRemove))
        try await poll.release("status")
        await refresh.value
        try expectFalse(store.isCurrent(row))
        try expectFalse(await store.changeQueue(row, .cancel, confirmed: true))
        try expectEqual(store.writeStates[.queue(target)]?.error?.message, "Queue changed. Review the current queue and try again.")
        let current = try require(store.queue(for: target).first)
        try expectTrue(current.canRemove)
        try expectEqual(current.snapshot.revision, 8)
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 1)
        await store.connect(serverURL: "https://other.example", token: "new-fixture")
        try expectFalse(await store.changeQueue(current, .cancel, confirmed: true))
        try expectEqual(store.writeStates[.queue(target)], nil)
    }

    func testOrderAndReceipts() async throws {
        let target = try UnitReference(host: "workshop", unit: "planner", unitID: unitID)
        for wrong in ["unit", "host", "revision", "order"] {
            let (store, transport) = await connect { request in
                var result = try JSONDecoder().decode(QueueSnapshot.self, from: Data(queueFixture.utf8))
                if wrong == "unit" { result.unit = "other" }
                if wrong != "revision" { result.revision = 8 }
                if wrong != "order" { result.messages.swapAt(0, 2) }
                return reply(request, payload: String(decoding: try JSONEncoder().encode(result), as: UTF8.self),
                             command: "queue reorder", host: wrong == "host" ? "other" : "workshop")
            }
            let row = try require(store.queue(for: target).first)
            try expectFalse(await store.changeQueue(row, .later))
            try expectTrue(store.writeStates[.queue(target)]?.isUncertain == true)
            try expectFalse(await store.changeQueue(row, .later))
            let posts = await transport.requests.filter { $0.httpMethod == "POST" }
            try expectEqual(posts.count, 1)
            try expectEqual(posts[0].url?.path, "/v1/queue/reorder")
            let body = try JSONSerialization.jsonObject(with: require(posts[0].httpBody)) as? [String:Any]
            try expectEqual(body?["message_ids"] as? [String], ["last","old","first"])
            try expectEqual(body?["revision"] as? String, "7")
        }
    }

    func testDemoQueue() async throws {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false)
        await store.startDemo()
        let demo = try UnitReference(host: "workshop", unit: "build-search", unitID: unitID)
        let conversation = try require(store.conversation(for: demo))
        try expectFalse(store.queue(for: demo)[0].canEdit)
        store.takeOver(conversation)
        let old = try require(store.queue(for: demo).first)
        let text = "  New plan\nλ "
        store.setDraft(text, for: .send(conversation))
        try expectTrue(await store.changeQueue(old, .edit(text)))
        try expectEqual(store.draft(for: .send(conversation)), text)
        try expectEqual(store.queue(for: demo).first?.text, text)
        try expectFalse(await store.changeQueue(old, .cancel, confirmed: true))
        try expectTrue(await store.changeQueue(store.queue(for: demo)[0], .later))
        let reordered = store.queue(for: demo)
        try expectEqual(reordered.filter(\.canEdit).last?.text, text)
        let unknown = try require(reordered.first(where: \.uncertain))
        try expectFalse(await store.changeQueue(unknown, .cancel))
        try expectTrue(await store.changeQueue(unknown, .cancel, confirmed: true))
        try expectFalse(store.queue(for: demo).contains(where: \.uncertain))
        let pending = try require(store.queue(for: demo).first(where: \.canEdit))
        try expectTrue(await store.changeQueue(pending, .cancel, confirmed: true))
        try expectFalse(store.queue(for: demo).contains { $0.text == pending.text })
        await store.setDemoOffline(true)
        try expectFalse(store.queue(for: demo).contains(where: \.canRemove))
    }
}
