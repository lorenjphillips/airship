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
        try expectEqual(store.composerActions(for: source), [.restart, .inspect])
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
        await store.loadHistory(on: target.host)
        let row = try require(store.history(on: target.host).first)
        try expectEqual(row.record.id, "h-222222222222")
        let resume = try require(store.reviewResume(row, name: target.unit))
        await store.confirmResume(resume)
        let resumed = try require(store.takeResumedThread(resume))
        try expectEqual(store.unit(resumed)?.session_id, "demo-session")
    }

    func testTitle() async throws {
        let (store, source) = try await demo()
        let owner = UUID()
        await store.selectUnit(source.target, owner: owner)
        let edit = try require(store.reviewSession(.title, for: source))
        try expectNil(store.reviewSession(.automatic, for: source))
        for text in ["  ", "two\nlines", String(repeating: "a", count: 121)] {
            try expectFalse(store.canConfirm(edit, title: text))
        }
        try expectEqual(edit.fields(" Plan "), ["target":"workshop:" + id, "launch_id":launch,
            "conversation_revision":"0", "expected_session":"demo-session", "text":"Plan"])
        try expectTrue(await store.confirmSession(edit, title: " Plan "))
        try expectEqual(store.writeStates[.session(source.target)], .succeeded("Title updated"))
        try expectTrue(store.canEditSettings(source, owner: owner))
        try expectEqual(store.unit(source.target)?.title, "Plan")
        let unchanged = try require(store.reviewSession(.title, for: source))
        try expectFalse(await store.confirmSession(unchanged, title: " Plan "))
        let reset = try require(store.reviewSession(.automatic, for: source))
        try expectTrue(await store.confirmSession(reset))
        try expectEqual(store.writeStates[.session(source.target)], .succeeded("Automatic title restored"))
        try expectTrue(store.canEditSettings(source, owner: owner))
        try expectNil(store.unit(source.target)?.title)
        try expectNil(store.reviewSession(.automatic, for: source))
    }

    func connected() async throws -> (MobileStore, ConversationReference, RecordingTransport) {
        let transport = RecordingTransport { [mode, result, id, launch] request in
            if request.httpMethod == "POST" {
                if request.url?.lastPathComponent == "title" {
                    let fields = try JSONDecoder().decode([String:String].self, from: request.httpBody ?? Data())
                    if result.get() == "incomplete" {
                        return reply(request, payload: #"{"unit":{"unit_id":"\#(id)","host":"workshop","title_edit_supported":true}}"#)
                    }
                    let manual = fields["text"] == "Plan"
                    mode.set(manual ? "manual" : "runtime")
                    let title = manual ? "Plan" : "Suggested"
                    let row = """
                    {"id":"workshop:planner","name":"planner","unit_id":"\(id)","host":"workshop",
                     "title":"\(title)","title_source":"\(mode.get())","title_edit_supported":true}
                    """
                    return reply(request, payload: #"{"unit":\#(row)}"#)
                }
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
            let activity = ["ended", "stopped"].contains(state) ? "stopped" : state == "idle" ? "idle" : "working"
            let row = """
            {"name":"planner","unit_id":"\(id)","launch_id":"\(state == "launch" ? String(repeating:"b",count:32) : launch)",
             "conversation_revision":\(state == "revision" ? 3 : 2),"session_id":"\(state == "session" ? "new" : "sample")",
             "role":"\(state == "lane" ? "lane" : "agent")","caps":{"restart":\(state != "unsupported"),"oneshot":\(state == "oneshot")},
             "title_source":"\(state == "manual" ? "manual" : "runtime")","title":"\(state == "manual" ? "Plan" : "Suggested")",
             "phase":"\(state == "stopped" ? "stopped" : "live")","activity":"\(activity)","permissions":{"read_only":\(state == "readonly")},
             "process_kind":"\(state == "command" ? "command" : "session")"}
            """
            let lane = { (name: String, parent: String, phase: String) in
                #"{"name":"\#(name)","unit_id":"u-\#(name)","role":"lane","parent":"\#(parent)","phase":"\#(phase)"}"#
            }
            var lanes = state.hasPrefix("lanes") ? [lane("one", "workshop:" + id, "live"), lane("two", "u-one", "live"),
                lane("done", id, "stopped"), lane("other", "u-other", "live")] : []
            if state == "lanes-more" { lanes.append(lane("three", id, "live")) }
            let elsewhere = lanes.joined(separator: ",")
            return reply(request, payload: #"{"hosts":[{"id":"workshop","reachable":true,"units":[\#(row)]},{"id":"box-b","reachable":true,"units":[\#(elsewhere)]}]}"#,
                         groups: state == "legacy" ? nil : #"["session-title","session-stop","session-restart","session-close"]"#)
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        let target = try UnitReference(host: "workshop", unit: "planner", unitID: id)
        return (store, try require(store.conversation(for: target)), transport)
    }

    func testTitleReceipts() async throws {
        let (store, source, _) = try await connected()
        let edit = try require(store.reviewSession(.title, for: source))
        mode.set("idle")
        await store.refresh()
        try expectTrue(await store.confirmSession(edit, title: "Plan"))
        let reset = try require(store.reviewSession(.automatic, for: source))
        try expectTrue(await store.confirmSession(reset))
        try expectEqual(store.unit(source.target)?.title, "Suggested")
        try expectTrue(store.sessionActions(for: source.target).contains(.stop))
        mode.set("manual")
        await store.refresh()
        result.set("incomplete")
        let incomplete = try require(store.reviewSession(.automatic, for: source))
        try expectFalse(await store.confirmSession(incomplete))
        try expectTrue(store.writeStates[.session(source.target)]?.isUncertain == true)
    }

    func testPhase() async throws {
        let (store, source, _) = try await connected()
        let stop = try require(store.reviewSession(.stop, for: source))
        for state in ["idle", "ended"] {
            mode.set(state)
            await store.refresh()
            try expectTrue(store.canConfirm(stop))
        }
        for action in [SessionAction.stop, .restart, .close] {
            let review = try require(store.reviewSession(action, for: source))
            try expectEqual(review.fields("")?["expected_phase"], "live")
            try expectTrue(review.impact.contains("interrupts"))
        }
        let close = try require(store.reviewSession(.close, for: source))
        mode.set("stopped")
        await store.refresh()
        try expectFalse(store.canConfirm(close))
        let stopped = try require(store.reviewSession(.close, for: source))
        try expectEqual(stopped.fields("")?["expected_phase"], "stopped")
        try expectFalse(stopped.impact.contains("interrupts"))
    }

    func testRunningLanes() async throws {
        let (store, source, transport) = try await connected()
        try expectNil(require(store.reviewSession(.stop, for: source)).fields("")?["with_lanes"])
        mode.set("lanes")
        await store.refresh()
        try expectNil(require(store.reviewSession(.restart, for: source)).fields("")?["with_lanes"])
        for next in ["lanes-more", "lanes"] {
            let review = try require(store.reviewSession(.close, for: source))
            try expectEqual(review.lanes, next == "lanes" ? 3 : 2)
            try expectTrue(review.impact.contains("also stops \(review.lanes) running lanes"))
            mode.set(next)
            await store.refresh()
            try expectEqual(store.canConfirm(review), next == "lanes")
        }
        let stop = try require(store.reviewSession(.stop, for: source))
        try expectTrue(await store.confirmSession(stop))
        let post = await transport.requests.first { $0.httpMethod == "POST" }
        try expectEqual(try JSONDecoder().decode([String:String].self, from: require(post?.httpBody))["with_lanes"], "yes")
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
