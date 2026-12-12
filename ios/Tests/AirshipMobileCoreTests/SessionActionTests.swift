import Foundation
@testable import AirshipMobileCore

@MainActor
final class SessionActionTests {
    let id = "u-abcdef0123456789abcdef0123456789"
    let launch = "abcdef0123456789abcdef0123456789"
    let mode = LockedBox("normal")
    let result = LockedBox("ok")

    func demo() async throws -> (MobileStore, ConversationReference) {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false)
        await store.startDemo()
        let target = try UnitReference(host: "workshop", unit: "review-ui", unitID: id)
        let source = try require(store.conversation(for: target))
        store.setDraft("Still here", for: .send(source))
        return (store, source)
    }

    func testLifecycle() async throws {
        let (store, source) = try await demo()
        let target = source.target
        try expectFalse(store.canUndoStop(source))
        let stop = try require(store.reviewSession(.stop, for: source))
        try expectTrue(stop.impact.contains("keep the session listed"))
        try expectTrue(await store.confirmSession(stop))
        try expectEqual(store.unit(target)?.activity, "stopped")
        try expectFalse(store.sessionActions(for: target).contains(.stop))
        try expectEqual(store.repairedSelection(target), target)
        try expectTrue(store.canUndoStop(source))
        try expectFalse(await store.confirmSession(stop))
        let undo = try require(store.reviewSession(.restart, for: source))
        store.cancelSession(undo)
        try expectFalse(await store.confirmSession(undo))
        try expectEqual(store.unit(target)?.activity, "stopped")
        let restart = try require(store.reviewSession(.restart, for: source))
        try expectTrue(await store.confirmSession(restart))
        let next = try require(store.conversation(for: target))
        try expectFalse(next == source)
        try expectFalse(store.canUndoStop(next))
        try expectTrue(store.recoverableDrafts.contains(source))
        try expectNil(store.reviewSession(.close, for: source))
        let archive = try require(store.reviewSession(.close, for: next))
        try expectTrue(archive.impact.contains("history"))
        try expectTrue(await store.confirmSession(archive))
        try expectNil(store.repairedSelection(target))
        try expectNil(store.unit(target))
        try expectEqual(store.host(target.host)?.history?.first?.session_id, "demo-session")
        try expectFalse(store.canUndoStop(next))
        try expectEqual(store.draft(for: .send(source)), "Still here")
    }

    func testTitle() async throws {
        let (store, source) = try await demo()
        let edit = try require(store.reviewSession(.title, for: source))
        try expectNil(store.reviewSession(.automatic, for: source))
        for text in ["  ", "two\nlines", String(repeating: "a", count: 121)] {
            try expectFalse(store.canConfirm(edit, title: text))
        }
        try expectEqual(edit.fields(" Plan "), ["target":"workshop:" + id, "launch_id":launch,
            "conversation_revision":"0", "expected_session":"demo-session", "text":"Plan"])
        try expectTrue(await store.confirmSession(edit, title: " Plan "))
        try expectEqual(store.unit(source.target)?.title, "Plan")
        let unchanged = try require(store.reviewSession(.title, for: source))
        try expectFalse(await store.confirmSession(unchanged, title: " Plan "))
        let reset = try require(store.reviewSession(.automatic, for: source))
        try expectTrue(await store.confirmSession(reset))
        try expectNil(store.unit(source.target)?.title)
        try expectNil(store.reviewSession(.automatic, for: source))
    }

    func connected() async throws -> (MobileStore, ConversationReference, RecordingTransport) {
        let transport = RecordingTransport { [mode, result, id, launch] request in
            if request.httpMethod == "POST" {
                switch result.get() {
                case "error": return reply(request, ok: false, error: #"{"kind":"refused","message":"Refused"}"#)
                case "lost":
                    mode.set("stopped")
                    throw URLError(.timedOut)
                case "wrong": return reply(request, payload: #"{"unit":"other","history_id":"h-123456abcdef"}"#)
                default:
                    mode.set("stopped")
                    return reply(request, payload: #"{"unit":"workshop:planner","history_id":"h-123456abcdef"}"#)
                }
            }
            guard request.url?.lastPathComponent == "status" else { return statusReply(request) }
            let state = mode.get()
            let row = """
            {"name":"planner","unit_id":"\(id)","launch_id":"\(state == "launch" ? String(repeating:"b",count:32) : launch)",
             "conversation_revision":\(state == "revision" ? 3 : 2),"session_id":"\(state == "session" ? "new" : "sample")",
             "role":"\(state == "lane" ? "lane" : "agent")","caps":{"restart":\(state != "unsupported"),"oneshot":\(state == "oneshot")},
             "activity":"\(state == "stopped" ? "stopped" : "working")","permissions":{"read_only":\(state == "readonly")},
             "process_kind":"\(state == "command" ? "command" : "session")"}
            """
            return reply(request, payload: #"{"hosts":[{"id":"workshop","reachable":true,"units":[\#(row)]}]}"#,
                         groups: state == "legacy" ? nil : #"["session-title","session-stop","session-restart","session-close"]"#)
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        let target = try UnitReference(host: "workshop", unit: "planner", unitID: id)
        return (store, try require(store.conversation(for: target)), transport)
    }

    func testRestrictions() async throws {
        let (store, source, transport) = try await connected()
        for state in ["session", "launch", "revision", "legacy", "readonly", "command", "lane", "oneshot", "unsupported"] {
            let action: SessionAction = switch state {
            case "unsupported": .restart
            case "session": .title
            default: .stop
            }
            let review = try require(store.reviewSession(action, for: source))
            mode.set(state)
            await store.refresh()
            try expectFalse(await store.confirmSession(review, title: "New title"))
            if ["lane", "oneshot"].contains(state) { try expectEqual(store.sessionActions(for: source.target), [.title]) }
            mode.set("normal")
            await store.refresh()
            try expectFalse(await store.confirmSession(review, title: "New title"))
        }
        try expectFalse(await transport.requests.contains { $0.httpMethod == "POST" })
        let stop = try require(store.reviewSession(.stop, for: source))
        try expectTrue(await store.confirmSession(stop))
        try expectTrue(store.canUndoStop(source))
        mode.set("session")
        await store.refresh()
        try expectFalse(store.canUndoStop(source))
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 1)
    }

    func testFailure() async throws {
        for outcome in ["error", "wrong", "lost"] {
            let (store, source, transport) = try await connected()
            result.set(outcome)
            let review = try require(store.reviewSession(.stop, for: source))
            try expectFalse(await store.confirmSession(review))
            try expectFalse(await store.confirmSession(review))
            let state = try require(store.writeStates[.session(source.target)])
            try expectEqual(state.isUncertain, outcome != "error")
            try expectEqual(store.sessionActions(for: source.target).isEmpty, outcome != "error")
            try expectFalse(store.canUndoStop(source))
            let posts = await transport.requests.filter { $0.httpMethod == "POST" }
            try expectEqual(posts.count, 1)
            try expectEqual(posts.first?.url?.path, "/v1/session/stop")
            try expectEqual(try JSONDecoder().decode([String:String].self, from: require(posts.first?.httpBody)),
                ["target":"workshop:" + id, "launch_id":launch, "conversation_revision":"2",
                 "expected_session":"sample", "expected_phase":"live", "confirm":"stop"])
        }
    }
}
