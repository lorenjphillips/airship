import Foundation
@testable import AirshipMobileCore

@MainActor
struct InboxTests {
    private func connect(_ transport: RecordingTransport, at time: TimeInterval? = nil) async -> MobileStore {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        if let time { store.clock = { time } }
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        return store
    }

    func testHostScopedCards() async throws {
        let partial = LockedBox(false)
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status":
                return reply(request, payload: #"""
                {"hosts":[{"id":"workshop","reachable":true,"units":[{"name":"planner","unit_id":"u-first","title":"Search experience"}]},
                {"id":"studio","label":"Design room","reachable":true,"units":[{"name":"planner","unit_id":"u-second"}]}]}
                """#)
            case "decisions":
                let ask = #"""
                {"host":"workshop","id":"d-123456abcdef","status":"open","action":null,"asker":{"kind":"unit","unit":"planner"},
                "age_s":125,"question":"Keep the change?","context":"Pending checks","recommendation":"  Keep it.  ",
                "options":[false,null," \tCafe\u0301\nYes  "]}
                """#
                if partial.get() {
                    let incomplete = #"{"host":"studio","id":"d-123456abcdef","status":"open"}"#
                    return reply(request, payload: #"{"decisions":["# + ask + "," + incomplete + "]}", ok: false,
                                 error: #"{"kind":"partial","details":{"hosts":{"studio":{"message":"Unavailable"}}}}"#)
                }
                let proposal = #"""
                {"host":"studio","id":"d-123456abcdef","status":"open","created":100,
                "asker":{"kind":"external","label":"helper","via_unit":"u-first","caller_host":"workshop"},
                "action":{"kind":"settings.change","summary":"  config set python example  ","runs":"studio"}}
                """#
                return reply(request, payload: #"{"decisions":["# + ask + "," + proposal + "]}")
            default: return statusReply(request)
            }
        }
        let store = await connect(transport, at: 3700)
        let now = Date(timeIntervalSince1970: 3700)
        let inbox = store.inbox(matching: "")
        let ask = try require(inbox.asks.first)
        let proposal = try require(inbox.proposals.first)
        let target = try require(ask.reference)
        let other = try require(proposal.reference)
        try expectEqual(ask.id, "workshop:d-123456abcdef")
        try expectEqual(proposal.id, "studio:d-123456abcdef")
        try expectEqual(ask.session?.id, "workshop:u-first")
        try expectEqual(proposal.session, ask.session)
        try expectTrue(proposal.attribution.contains("on workshop · Host studio"))
        try expectTrue(ask.attribution(at: now).contains("2m ago"))
        try expectTrue(proposal.attribution(at: now).contains("1h ago"))
        let change = try require(proposal.decision.action)
        try expectEqual(change.summary, "  config set python example  ")
        try expectFalse(change.scope.contains("studio"))
        try expectTrue(change.warning.contains("studio"))
        try expectEqual(store.inbox(matching: " HELPER ").proposals.first?.reference, other)
        try expectEqual(store.inbox(matching: "design room").proposals.count, 1)
        try expectEqual(store.inbox(matching: "search experience").asks.first?.reference, target)
        try expectEqual(store.inbox(matching: "pending").asks.count, 1)
        try expectTrue(store.inbox(matching: "absent").isEmpty)
        try expectEqual(store.needsCount, 2)
        try expectFalse(await store.answer(other, text: "Approve"))
        store.clock = { 4000 }
        await store.refresh()
        let later = Date(timeIntervalSince1970: 7600)
        try expectTrue(try require(store.card(for: target)).attribution(at: later).contains("1h ago"))
        partial.set(true)
        await store.refresh()
        try expectEqual(store.card(for: other)?.decision, proposal.decision)
        try expectEqual(store.inboxIssue(on: other.host)?.message, "Unavailable")
        try expectFalse(store.canAnswer(other))
        try expectTrue(store.canAnswer(target))
        let option = try require(ask.decision.options?.first)
        try expectEqual(ask.decision.recommendation, "  Keep it.  ")
        store.setDraft(option, for: .answer(target))
        try expectTrue(await store.answer(target, text: store.draft(for: .answer(target))))
        try expectFalse(await store.answer(target, text: "Again"))
        try expectEqual(store.decisions, [proposal.decision])
        let posts = await transport.requests.filter { $0.httpMethod == "POST" }
        try expectEqual(posts.count, 1)
        let body = try JSONDecoder().decode([String: String].self, from: require(posts.first?.httpBody))
        try expectEqual(body["host"], target.host)
        try expectEqual(body["id"], target.decisionID)
        try expectEqual(Array(try require(body["text"]).utf8), Array(" \tCafe\u{301}\nYes  ".utf8))
    }

    func testReadOnlyActionsAndDelivery() async throws {
        let rows = LockedBox(decisionsFixture)
        let transport = RecordingTransport { request in
            request.url?.lastPathComponent == "decisions" ? reply(request, payload: rows.get()) : statusReply(request)
        }
        let store = await connect(transport)
        let target = try require(store.decisions.first?.reference)
        store.setDraft("Keep this", for: .answer(target))
        rows.set(#"""
        {"decisions":[{"host":"workshop","id":"d-123456abcdef","status":"open","asker_live":false,
        "asker":{"kind":"unit","unit":"planner"},"age_s":"bad","context":42,"options":[null,"Exact"]}]}
        """#)
        await store.refresh()
        let ordinary = try require(store.card(for: target))
        try expectNil(ordinary.session)
        try expectEqual(ordinary.decision.options, ["Exact"])
        try expectTrue(store.canAnswer(target))
        let host = #"""
        {"kind":"host.add","host_id":"build-box","ssh":"builder","check":{"verdict":"warn","checks":[null,4,
        {"level":"warn","title":"Storage","detail":"Space low","remedy":"Review usage"},{"id":"network","level":3}]},
        "error":{"message":"Failed fixture-secret","hint":"Retry on Mac"}}
        """#
        for action in [host, #"{"kind":"future.action"}"#, #"{"kind":42,"check":true}"#, "{}", "[]", "true", "42", #""unknown""#] {
            rows.set(#"""
            {"decisions":[{"host":"workshop","id":"d-123456abcdef","status":"open","question":"Apply?","recommendation":"Apply",
            "age_s":1e100,"asker":{"unit":false},"context":4,"action":\#(action)}]}
            """#)
            await store.refresh()
            let card = try require(store.inbox(matching: "").proposals.first)
            let proposal = try require(card.decision.action)
            try expectFalse(store.canAnswer(target))
            try expectFalse(await store.answer(target, text: "Apply"))
            if action == host {
                try expectTrue(proposal.scope.contains("build-box via SSH alias builder"))
                try expectEqual(proposal.checks, ["Host checks · warn", "warn · Storage · Space low · Review usage", "Unknown · network"])
                try expectEqual(proposal.error?.message, "Failed <redacted>")
                try expectEqual(store.inbox(matching: "space low").proposals.count, 1)
            } else {
                try expectEqual(proposal.title, "Unsupported proposal")
            }
        }
        for (state, hint) in [
            (#""status":"moving","moving_to":"studio""#, "studio"),
            (#""status":"moving","moving_from_status":"delivery_unknown""#, "Terminal"),
            (#""status":"delivery_unknown","delivery_pending":true"#, "Confirming"),
            (#""status":"delivery_unknown","delivery_hint":"Inspect output""#, "Inspect output"),
            (#""status":"open","delivery_pending":true"#, "Confirming")
        ] {
            rows.set(#"{"decisions":[{"host":"workshop","id":"d-123456abcdef","answer":"Previous",\#(state)}]}"#)
            await store.refresh()
            let card = try require(store.card(for: target))
            try expectTrue(card.inspection?.contains(hint) == true)
            try expectEqual(card.decision.answer, "Previous")
            store.acknowledgeUncertain(.answer(target))
            try expectFalse(await store.answer(target, text: "Retry"))
        }
        rows.set(#"""
        {"decisions":[{"host":"workshop","id":"d-123456abcdef","status":"open"},
        {"host":"workshop","id":"d-123456abcdef","status":"open","action":{}}]}
        """#)
        await store.refresh()
        try expectNil(store.inbox(matching: "").asks.first?.reference)
        try expectFalse(await store.answer(target, text: "Ambiguous"))
        try expectEqual(store.draft(for: .answer(target)), "Keep this")
        try expectTrue(await transport.requests.allSatisfy { $0.httpMethod == "GET" })
    }

    func testBlockers() async throws {
        let transport = RecordingTransport { request in
            guard request.url?.lastPathComponent == "status" else { return statusReply(request) }
            return reply(request, payload: #"""
            {"ts":160,"hosts":[{"id":"workshop","reachable":true,"units":[
            {"name":"limited","activity":"working","blocked":{"kind":"limit","since":100,"until":1800000000,"account":"demo"}},
            {"name":"folder","blocked":{"kind":"trust","text":"Inspect project"}},
            {"name":"signin","blocked":{"kind":"login","text":false}},
            {"name":"resume-work","blocked":{"kind":"picker"}},
            {"name":"first-run","blocked":{"kind":"setup"}},
            {"name":"confirm","activity":"idle","blocked":{"kind":"bypass_confirm"}}]}]}
            """#)
        }
        let store = await connect(transport, at: 40)
        let blockers = store.inbox(matching: "").blocked
        try expectEqual(blockers.count, 6)
        for (kind, hint) in ["limit":"switch accounts", "trust":"folder", "login":"Sign in", "picker":"conversation", "setup":"first-run setup", "bypass_confirm":"skipped"] {
            let blocked = try require(blockers.first { $0.unit.blocked?.kind == kind }?.unit.blocked)
            try expectTrue(blocked.guidance.contains(hint))
        }
        let limit = try require(store.inbox(matching: "DEMO").blocked.first?.unit.blocked)
        try expectEqual(store.age(of: limit, at: Date(timeIntervalSince1970: 100)), "2m ago")
        try expectTrue(limit.guidance.contains(Date(timeIntervalSince1970: 1800000000).formatted()))
        try expectEqual(store.inbox(matching: "project").blocked.first?.id.unit, "folder")
        try expectEqual(store.needsCount, 7)
    }
}
