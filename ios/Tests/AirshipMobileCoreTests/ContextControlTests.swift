import Foundation
@testable import AirshipMobileCore

@MainActor
final class ContextControlTests {
    let owner = UUID()
    let id = "u-0123456789abcdef0123456789abcdef"
    let launch = "abcdef0123456789abcdef0123456789"
    let mode = LockedBox("idle")
    let result = LockedBox("normal")
    let gate = GatedTransport()

    func connected() async throws -> (MobileStore, ConversationReference, RecordingTransport) {
        let transport = RecordingTransport { [id, launch, mode, result, gate] request in
            if request.httpMethod == "POST" {
                switch result.get() {
                case "wait": return try await gate.data(for: request)
                case "lost": throw URLError(.timedOut)
                case "refused": return reply(request, ok: false, error: #"{"kind":"not_ready","code":"busy","message":"Gate closed","hint":"Wait"}"#)
                case "admitted": return reply(request, ok: false, error: #"{"kind":"not_ready","code":"busy","details":{"operation_id":"sample"}}"#)
                case "wrong": return reply(request, payload: #"{"unit":"workshop:planner","auto":false}"#, host: "other")
                case "unconfirmed": return reply(request, payload: #"{"unit":"workshop:planner","mode":"compact","phase":"requested","delivery":{"unit":"planner","result":"unconfirmed"}}"#)
                default: break
                }
                if request.url?.lastPathComponent == "auto" {
                    let fields = try JSONDecoder().decode([String:String].self, from: request.httpBody ?? Data())
                    mode.set(fields["state"] == "on" ? "idle" : "off")
                    return reply(request, payload: #"{"unit":"workshop:planner","auto":\#(mode.get() != "off")}"#)
                }
                return reply(request, payload: #"{"unit":"workshop:planner","mode":"compact","phase":"requested","delivery":{"unit":"planner","result":"sent"}}"#)
            }
            guard request.url?.lastPathComponent == "status" else { return statusReply(request) }
            let state = mode.get()
            let caps = switch state {
            case "nudgesOnly": #"{"refresh":false,"auto":true}"#
            case "refreshOnly": #"{"refresh":true,"auto":false}"#
            case "unsupported", "adopted": #"{"refresh":false}"#
            default: #"{"refresh":true}"#
            }
            let row = """
            {"name":"planner","unit_id":"\(id)","process_kind":"session","phase":"live","runtime":"stub",
             "activity":"\(state == "busy" ? "working" : "idle")","launch_id":"\(state == "launch" ? String(repeating:"a",count:32) : launch)",
             "conversation_revision":\(state == "revision" ? 4 : 3),"ctx_tokens":42,"ctx_limit":90,"ctx_window":100,
             "move":\(state == "moving" ? #"{"state":"copying"}"# : "null"),"pending":\(state == "pending" ? "{}" : "null"),
             "caps":\(caps),
             "caps_reason":\(state == "adopted" ? #""adopted in place: reparent to enable""# : "null"),
             "auto":\(state != "off"),"permissions":{"read_only":\(state == "readonly")},
             "refresh":{"phase":"\(state == "handoff" ? "handoff_intent" : "")","cooldown_until":\(state == "cooldown" ? "4102444800" : "null")}}
            """
            let groups = state == "auto" || state == "refresh" ? "[\"\(state)\"]" : #"["refresh","auto"]"#
            return reply(request, payload: #"{"hosts":[{"id":"workshop","reachable":\#(state != "stale"),"units":[\#(row)]}]}"#,
                         groups: state == "legacy" ? nil : groups)
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        let target = try UnitReference(host: "workshop", unit: "planner", unitID: id)
        await store.selectUnit(target, owner: owner)
        return (store, try require(store.conversation(for: target)), transport)
    }

    func testGuards() async throws {
        let (store, source, transport) = try await connected()
        for state in ["unsupported","adopted","moving","busy","pending","readonly","handoff","stale","legacy","launch","revision","off"] {
            let review = try require(store.reviewContext(.auto(false), for: source, owner: owner))
            mode.set(state)
            await store.refresh()
            try expectNil(store.contextReview)
            try expectNil(store.reviewContext(.auto(false), for: source, owner: owner))
            if state != "off" { try expectNil(store.reviewContext(.refresh, for: source, owner: owner)) }
            mode.set("idle")
            await store.refresh()
            try expectFalse(await store.confirmContext(review))
        }
        let refresh = try require(store.reviewContext(.refresh, for: source, owner: owner))
        try expectTrue(refresh.summary.contains("42 used"))
        mode.set("cooldown")
        await store.refresh()
        try expectFalse(await store.confirmContext(refresh))
        try expectNil(store.reviewContext(.refresh, for: source, owner: owner))
        let after = Date(timeIntervalSince1970: 4102444800)
        try expectNil(store.contextRestriction(.refresh, for: source, owner: owner, now: after))
        try expectTrue(store.unit(source.target)?.refreshSummary().contains("Cooldown until") == true)
        let disable = try require(store.reviewContext(.auto(false), for: source, owner: owner))
        store.cancelContext(disable)
        try expectFalse(await store.confirmContext(disable))
        try expectTrue(await transport.requests.allSatisfy { $0.httpMethod == "GET" })
    }

    func testUnitCapabilities() async throws {
        mode.set("nudgesOnly")
        let (store, source, transport) = try await connected()
        try expectNil(store.reviewContext(.refresh, for: source, owner: owner))
        let disable = try require(store.reviewContext(.auto(false), for: source, owner: owner))
        try expectTrue(await store.confirmContext(disable))
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.map { $0.url?.lastPathComponent }, ["auto"])

        mode.set("refreshOnly")
        await store.refresh()
        try expectNil(store.reviewContext(.auto(false), for: source, owner: owner))
        _ = try require(store.reviewContext(.refresh, for: source, owner: owner))
    }

    func testRequests() async throws {
        let (store, source, transport) = try await connected()
        var body = ["target":"workshop:" + id, "launch_id":launch, "conversation_revision":"3"]
        for action in [ContextAction.auto(false), .auto(true), .refresh] {
            let name = action == .refresh ? "refresh" : "auto"
            mode.set(action == .auto(true) ? "off" : name)
            await store.refresh()
            if action == .refresh { try expectNil(store.reviewContext(.auto(false), for: source, owner: owner)) }
            if action == .auto(false) { try expectNil(store.reviewContext(.refresh, for: source, owner: owner)) }
            let review = try require(store.reviewContext(action, for: source, owner: owner))
            try expectTrue(await store.confirmContext(review))
            try expectFalse(await store.confirmContext(review))
            let request = try require(await transport.requests.last { $0.httpMethod == "POST" })
            try expectEqual(request.url?.absoluteString, "https://demo.invalid/v1/" + name)
            body["state"] = action == .refresh ? nil : action == .auto(true) ? "on" : "off"
            try expectEqual(try JSONDecoder().decode([String:String].self, from: require(request.httpBody)), body)
        }
        try expectEqual(store.writeStates[.context(source.target)], .succeeded("Refresh requested"))
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 3)
    }

    func testOutcomes() async throws {
        let (store, source, transport) = try await connected()
        let key = WriteKey.context(source.target)
        result.set("refused")
        let review = try require(store.reviewContext(.refresh, for: source, owner: owner))
        try expectFalse(await store.confirmContext(review))
        try expectEqual(store.writeStates[key]?.error?.message, "Gate closed")
        try expectEqual(store.writeStates[key]?.error?.hint, "Wait")
        for failure in ["wrong","lost","admitted","unconfirmed"] {
            result.set(failure)
            let action: ContextAction = failure == "unconfirmed" ? .refresh : .auto(false)
            let change = try require(store.reviewContext(action, for: source, owner: owner))
            try expectFalse(await store.confirmContext(change))
            try expectTrue(store.writeStates[key]?.isUncertain == true)
            try expectFalse(await store.confirmContext(change))
            try expectNil(store.reviewContext(.refresh, for: source, owner: owner))
            try expectNil(store.reviewContext(.auto(false), for: source, owner: owner))
            store.acknowledgeUncertain(key)
        }
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 5)
    }

    func testLate() async throws {
        let (store, source, transport) = try await connected()
        result.set("wait")
        await gate.hold("auto")
        let review = try require(store.reviewContext(.auto(false), for: source, owner: owner))
        let writing = Task { await store.confirmContext(review) }
        await gate.waitFor("auto")
        try expectEqual(store.writeStates[.context(source.target)], .sending)
        try expectEqual(store.unit(source.target)?.auto, true)
        try expectNil(store.reviewContext(.refresh, for: source, owner: owner))
        mode.set("launch")
        await store.refresh()
        try await gate.release("auto", payload: #"{"unit":"workshop:planner","auto":false}"#)
        try expectFalse(await writing.value)
        try expectTrue(store.writeStates[.context(source.target)]?.isUncertain == true)
        try expectEqual(store.unit(source.target)?.auto, true)
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 1)
    }

    func testDemo() async throws {
        let (store, source) = try await SessionActionTests().demo()
        let target = source.target
        await store.selectUnit(target, owner: owner)
        store.reviewDialog(target, owner: owner)
        try await eventually { store.dialog?.options.first != nil }
        let option = try require(store.dialog?.options.first)
        store.selectDialogOption(option)
        await store.confirmDialogOption(option)
        store.takeOver(source)
        let off = try require(store.reviewContext(.auto(false), for: source, owner: owner))
        try expectTrue(await store.confirmContext(off))
        try expectEqual(store.unit(target)?.auto, false)
        let refresh = try require(store.reviewContext(.refresh, for: source, owner: owner))
        try expectTrue(await store.confirmContext(refresh))
        try expectEqual(store.writeStates[.context(target)], .succeeded("Refresh request queued"))
        try expectEqual(store.unit(target)?.refresh?.phase, "handoff")
        try expectNil(store.reviewContext(.refresh, for: source, owner: owner))
    }
}
