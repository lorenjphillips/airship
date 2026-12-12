import Foundation
@testable import AirshipMobileCore

private let firstID = "u-0123456789abcdef0123456789abcdef"
private let nextID = "u-abcdef0123456789abcdef0123456789"
private let firstLaunch = "abcdef0123456789abcdef0123456789"
private let nextLaunch = "0123456789abcdef0123456789abcdef"

private func snapshot(_ extra: String = "", name: String = "planner", id: String = firstID,
                      launch: String = firstLaunch, revision: UInt64 = 0) -> String {
    """
    {"hosts":[{"id":"box-a","reachable":true,"units":[
      {"name":"\(name)","unit_id":"\(id)","launch_id":"\(launch)","conversation_revision":\(revision)\(extra)},
      {"name":"other","unit_id":"u-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","launch_id":"\(firstLaunch)","conversation_revision":0}
    ]}]}
    """
}

@MainActor
final class ConversationTests {
    private let status = LockedBox(snapshot())
    private let gate = GatedTransport()

    private func connect(guarded: Bool = true) async -> (MobileStore, RecordingTransport) {
        let transport = RecordingTransport { [status, gate] request in
            switch request.url?.lastPathComponent {
            case "status":
                return reply(request, payload: status.get(), groups: guarded ? #"["conversation-send"]"# : nil)
            case "send":
                return try await gate.data(for: request)
            default: return statusReply(request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        return (store, transport)
    }

    private func current(_ store: MobileStore) throws -> ConversationReference {
        let id = try require(store.hosts.first?.units?.first?.reference(on: "box-a"))
        return try require(store.conversation(for: id))
    }

    func testSendContract() async throws {
        for guarded in [true, false] {
            status.set(snapshot(revision: 12))
            let (store, transport) = await connect(guarded: guarded)
            let original = try current(store)
            let text = "  --exact λ\n "
            store.setDraft(text, for: .send(original))
            status.set(snapshot(name: "renamed", revision: 12))
            await store.refresh()
            let renamed = try current(store)
            try expectEqual(original, renamed)
            try expectEqual(store.draft(for: .send(renamed)), text)
            await gate.hold("send")
            let task = Task { await store.send(to: original, text: text) }
            await gate.waitFor("send")
            try await gate.release("send", payload: #"{"unit":"renamed","result":"queued"}"#)
            try expectTrue(await task.value)
            try expectEqual(store.draft(for: .send(original)), "")
            try expectEqual(store.writeStates[.send(renamed)], .succeeded("Queued"))
            let post = try require(await transport.requests.first { $0.httpMethod == "POST" })
            try expectEqual(post.url?.path, guarded ? "/v1/conversation/send" : "/v1/send")
            var expected = ["target": "box-a:" + firstID, "text": text]
            if guarded {
                expected["launch_id"] = firstLaunch
                expected["conversation_revision"] = "12"
            }
            try expectEqual(try JSONDecoder().decode([String: String].self, from: require(post.httpBody)), expected)
            store.disconnect()
        }
    }

    func testStaleAndReadOnly() async throws {
        let (store, transport) = await connect()
        let original = try current(store)
        for changed in [snapshot(launch: nextLaunch), snapshot(revision: 1), snapshot(id: nextID)] {
            status.set(changed)
            await store.refresh()
            try expectFalse(original == current(store))
            try expectFalse(await store.send(to: original, text: "Stale"))
        }
        for extra in [#","process_kind":"command""#, #","role":"lane""#,
                      #","activity":"moving""#, #","move":{"state":"active"}"#, #","activity":"done""#,
                      #","activity":"stopped""#, #","activity":"failed""#,
                      #","result":{"exit_code":0,"summary":{"detail":"Complete"}}"#] {
            status.set(snapshot(extra))
            await store.refresh()
            try expectEqual(store.phase, .online)
            let source = try current(store)
            guard case .readOnly = store.composerMode(for: source) else { try fail("Expected read-only for \(extra)") }
            store.takeOver(source)
            try expectFalse(await store.send(to: source, text: "Blocked"))
        }
        for malformed in [snapshot(launch: ""), snapshot(id: "planner"), statusFixture] {
            status.set(malformed)
            await store.refresh()
            let id = try require(store.directory.sections.first?.sessions.first { $0.id.unit == "planner" }?.id)
            try expectFalse(await store.send(to: require(store.conversation(for: id)), text: "No downgrade"))
        }
        try expectFalse(await transport.requests.contains { $0.httpMethod == "POST" })
    }

    func testLegacyReplacement() async throws {
        let row = #"{"hosts":[{"id":"box-a","reachable":true,"units":[{"name":"planner","parent":"owner","session_id":"first","started":1}]}]}"#
        status.set(row)
        let (store, transport) = await connect(guarded: false)
        let original = try current(store)
        store.takeOver(original)
        store.setDraft("Keep", for: .send(original))
        try expectFalse(store.canDiscard(original))
        for changed in [row.replacingOccurrences(of: "first", with: "second"), row.replacingOccurrences(of: "1", with: "2")] {
            status.set(changed)
            await store.refresh()
            let replacement = try current(store)
            try expectEqual(store.composerMode(for: replacement), .takeoverRequired)
            try expectEqual(store.draft(for: .send(replacement)), "")
            try expectFalse(await store.send(to: original, text: "Keep"))
            try expectEqual(store.recoverableDrafts, [original])
        }
        try expectTrue(store.canDiscard(original))
        store.discard(original)
        try expectEqual(store.draft(for: .send(original)), "")
        try expectTrue(store.recoverableDrafts.isEmpty)
        try expectFalse(await transport.requests.contains { $0.httpMethod == "POST" })
    }

    func testTakeoverAndRecovery() async throws {
        let runner = #","process_kind":"runner""#
        status.set(snapshot(runner))
        let (store, transport) = await connect()
        let old = try current(store)
        let text = "  Keep e\u{301}  \n"
        try expectFalse(await store.send(to: old, text: text))
        store.takeOver(old)
        store.setDraft(text, for: .send(old))
        try expectTrue(store.canSubmit(old))
        status.set(snapshot(runner + #","session_id":"bound""#))
        await store.refresh()
        try expectEqual(store.composerMode(for: old), .takeoverRequired)
        store.takeOver(old)
        status.set(snapshot(runner + #","session_id":"bound""#, revision: 1))
        await store.refresh()
        let revised = try current(store)
        try expectEqual(store.composerMode(for: revised), .takeoverRequired)
        try expectEqual(store.recoverableDrafts, [old])
        try expectFalse(store.recover(old, into: revised))
        store.takeOver(revised)
        store.setDraft("New", for: .send(revised))
        try expectFalse(store.recover(old, into: revised))
        store.setDraft("", for: .send(revised))
        try expectTrue(store.recover(old, into: revised))
        try expectEqual(Data(store.draft(for: .send(revised)).utf8), Data(text.utf8))
        try expectTrue(store.recoverableDrafts.isEmpty)
        status.set(snapshot(#","parent":"owner""#, launch: nextLaunch, revision: 1))
        await store.refresh()
        let relaunched = try current(store)
        try expectEqual(store.composerMode(for: relaunched), .takeoverRequired)
        store.takeOver(relaunched)
        status.set(snapshot(#","role":"lane","runtime":"stub""#, id: nextID, launch: nextLaunch, revision: 1))
        await store.refresh()
        let replacement = try current(store)
        try expectEqual(store.composerMode(for: replacement), .takeoverRequired)
        try expectEqual(store.draft(for: .send(replacement)), "")
        store.takeOver(replacement)
        try expectTrue(store.recover(revised, into: replacement))
        store.setForeground(false)
        try expectEqual(store.composerMode(for: replacement), .takeoverRequired)
        try expectFalse(await transport.requests.contains { $0.httpMethod == "POST" })
        store.disconnect()
        try expectTrue(store.drafts.isEmpty)
    }

    func testSlowSend() async throws {
        let (store, transport) = await connect()
        let old = try current(store)
        let text = "é"
        store.setDraft(text, for: .send(old))
        let owner = UUID()
        await store.selectUnit(old.target, owner: owner)
        await gate.hold("send")
        let task = Task { await store.send(to: old, text: text) }
        await gate.waitFor("send")
        let other = try require(store.directory.sections.first?.sessions.first { $0.id.unit == "other" })
        await store.selectUnit(other.id, owner: UUID())
        try expectFalse(store.isSelected(old, owner: owner))
        let selected = try require(store.conversation(for: other.id))
        store.setDraft(text, for: .send(selected))
        store.setDraft("e\u{301}", for: .send(old))
        status.set(snapshot(revision: 1))
        await store.refresh()
        let revised = try current(store)
        try expectEqual(store.writeStates[.send(old)], .sending)
        try expectNil(store.writeStates[.send(revised)])
        try expectFalse(store.recover(old, into: revised))
        store.setDraft(text, for: .send(revised))
        try await gate.release("send", payload: #"{"unit":"planner","result":"sent"}"#)
        try expectTrue(await task.value)
        try expectEqual(Data(store.draft(for: .send(old)).utf8), Data("e\u{301}".utf8))
        for untouched in [selected, revised] {
            try expectEqual(store.draft(for: .send(untouched)), text)
            try expectNil(store.writeStates[.send(untouched)])
        }
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 1)
    }

    func testBackgroundAndLimits() async throws {
        let (store, transport) = await connect()
        let old = try current(store)
        let text = String(repeating: "λ", count: 8192)
        for invalid in [text + "x", String(repeating: "\n", count: 16383) + "a", "a\0b"] {
            try expectFalse(await store.send(to: old, text: invalid))
            try expectEqual(store.writeStates[.send(old)]?.error?.kind, .invalidInput)
        }
        store.setDraft(text, for: .send(old))
        await gate.hold("send")
        let task = Task { await store.send(to: old, text: text) }
        await gate.waitFor("send")
        store.setForeground(false)
        status.set(snapshot(id: nextID))
        store.setForeground(true)
        try await eventually { store.phase == .online }
        try await gate.release("send", payload: #"{"unit":"planner","result":"sent"}"#)
        try expectFalse(await task.value)
        let replacement = try current(store)
        try expectNil(store.writeStates[.send(replacement)])
        try expectTrue(store.writeStates[.send(old)]?.isUncertain == true)
        try expectTrue(store.writeStates[.send(old)]?.error?.hint?.contains(old.label) == true)
        try expectFalse(store.recover(old, into: replacement))
        try expectFalse(store.canDiscard(old))
        store.discard(old)
        store.acknowledgeUncertain(.send(old))
        try expectTrue(store.canDiscard(old))
        try expectTrue(store.recover(old, into: replacement))
        try expectEqual(store.draft(for: .send(replacement)), text)
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 1)
    }
}
