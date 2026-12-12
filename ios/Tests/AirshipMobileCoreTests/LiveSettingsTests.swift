import Foundation
@testable import AirshipMobileCore

@MainActor
final class LiveSettingsTests {
    let owner = UUID()
    let gate = GatedTransport()
    let extra = LockedBox("")
    let enabled = LockedBox(true)
    let refusal = LockedBox(false)
    let target = "u-0123456789abcdef0123456789abcdef"
    let launch = "abcdef0123456789abcdef0123456789"

    func connected() async throws -> (MobileStore, ConversationReference, RecordingTransport) {
        let demo = DemoTransport()
        let transport = RecordingTransport { [gate, refusal, extra, enabled, target, launch] request in
            switch request.url?.lastPathComponent {
            case "status":
                let row = """
                {"name":"planner","unit_id":"\(target)","launch_id":"\(extra.get() == "new" ? String(repeating:"a", count:32) : launch)",
                "conversation_revision":2,"process_kind":"session","activity":"working","session_id":"thread",
                "account":"stub:team","blocked":{"kind":"limit"},"runtime":"stub","model":"sample-large","effort":"high",
                "caps":{"restart":\(extra.get() != "unsupported"),"refresh":true}\(extra.get().hasPrefix(",") ? extra.get() : "")}
                """
                return reply(request, payload: #"{"hosts":[{"id":"workshop","reachable":true,"units":[\#(row)]}]}"#,
                             groups: enabled.get() ? #"["launch-read","live-settings"]"# : nil)
            case "set", "restart":
                if refusal.get() { return reply(request, ok: false, error: #"{"kind":"refused","message":"Declined"}"#) }
                return try await gate.data(for: request)
            case "peek", "decisions": return statusReply(request)
            default: return try await demo.data(for: request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        let ref = try UnitReference(host: "workshop", unit: "planner", unitID: target)
        await store.selectUnit(ref, owner: owner)
        let source = try require(store.conversation(for: ref))
        store.setDraft(" Keep me\n", for: .send(source))
        await store.loadSettings(source, owner: owner)
        return (store, source, transport)
    }

    func testSettings() async throws {
        let (store, source, transport) = try await connected()
        let draft = try require(store.settings)
        try expectNil(draft.review)
        try expectTrue(draft.canWait && draft.usage.contains("86%"))
        try expectEqual(draft.picker.efforts, ["low", "high"])
        draft.picker.effort = "low"
        draft.picker.selection = try require(draft.picker.choices.first)
        try expectEqual(draft.picker.effort, "")
        try expectTrue(draft.picker.efforts.isEmpty)
        draft.limit = "96%"
        try expectNil(draft.review)
        draft.limit = "70%"
        let review = try require(draft.review)
        try expectTrue(review.summary.contains("Effort high kept"))
        await gate.hold("set")
        let task = Task { await store.confirm(review, allowInterruption: false) }
        await gate.waitFor("set")
        try expectTrue(store.isWriting)
        try expectFalse(store.canSubmit(source))
        try expectFalse(await store.confirm(review, allowInterruption: true))
        try await gate.release("set", payload: #"{"unit":"planner","apply":"idle","pending":true}"#)
        try expectTrue(await task.value)
        try expectFalse(await store.confirm(review, allowInterruption: true))
        let posts = await transport.requests.filter { $0.httpMethod == "POST" }
        try expectEqual(posts.count, 1)
        try expectEqual(try JSONDecoder().decode([String:String].self, from: require(posts.first?.httpBody)),
                        ["target":"workshop:" + target, "launch_id":launch, "conversation_revision":"2",
                         "provider":"lab","model":"sample-large","ctx_limit":"70%","apply":"idle"])
        extra.set(#","pending":{"model":"sample-large","provider":"lab","apply":"idle","ctx_limit":84000},"model_warning":"Check limits""#)
        await store.refresh()
        try expectFalse(store.canEditSettings(source, owner: owner))
        let status = try require(store.unit(source.target)).settingsSummary
        try expectTrue(status.contains("Pending (idle)") && status.contains("lab") && status.contains("Check limits"))
        try expectEqual(store.draft(for: .send(source)), " Keep me\n")
    }

    func testRestart() async throws {
        let (store, source, transport) = try await connected()
        let draft = try require(store.settings)
        try expectEqual(draft.accounts, ["stub:studio"])
        for account in ["other:studio","stub:guest","stub:team"] {
            draft.account = account
            try expectNil(draft.review)
        }
        draft.account = "stub:studio"
        let review = try require(draft.review)
        try expectFalse(await store.confirm(review, allowInterruption: false))
        try expectFalse(await transport.requests.contains { $0.httpMethod == "POST" })
        await gate.hold("restart")
        let task = Task { await store.confirm(review, allowInterruption: true) }
        await gate.waitFor("restart")
        try await gate.release("restart", payload: #"{"unit":"workshop:planner","resumed":true,"session_id":"other"}"#)
        try expectFalse(await task.value)
        let post = try require(await transport.requests.first { $0.httpMethod == "POST" })
        try expectEqual(try JSONDecoder().decode([String:String].self, from: require(post.httpBody)),
                        ["target":"workshop:" + target, "launch_id":launch, "conversation_revision":"2",
                         "account":"stub:studio","interrupt":"yes"])
        try expectTrue(store.writeStates[.settings(source.target)]?.isUncertain == true)
        try expectFalse(store.canEditSettings(source, owner: owner))
        try expectFalse(await store.confirm(review, allowInterruption: true))
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 1)
        try expectEqual(store.draft(for: .send(source)), " Keep me\n")
    }

    func testInvalidation() async throws {
        let (store, source, transport) = try await connected()
        let draft = try require(store.settings)
        draft.immediate = true
        draft.limit = "80000"
        let review = try require(draft.review)
        try expectFalse(await store.confirm(review, allowInterruption: false))
        store.cancelSettings(owner: owner)
        try expectFalse(await store.confirm(review, allowInterruption: true))
        try expectFalse(await transport.requests.contains { $0.httpMethod == "POST" })
        await store.loadSettings(source, owner: owner)
        let next = try require(store.settings)
        next.picker.effort = "low"
        refusal.set(true)
        try expectFalse(await store.confirm(require(next.review), allowInterruption: false))
        try expectEqual(store.writeStates[.settings(source.target)]?.error?.message, "Declined")
        await store.loadSettings(source, owner: owner)
        let old = try require(store.settings)
        old.limit = "75%"
        extra.set("new")
        await store.refresh()
        try expectFalse(await store.confirm(require(old.review), allowInterruption: true))
        extra.set(#","permissions":{"read_only":true}"#)
        await store.refresh()
        try expectFalse(store.canEditSettings(source, owner: owner))
        extra.set("unsupported")
        await store.refresh()
        try expectFalse(store.canEditSettings(source, owner: owner))
        enabled.set(false)
        extra.set("")
        await store.refresh()
        try expectFalse(store.canEditSettings(source, owner: owner))
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 1)
        try expectEqual(store.draft(for: .send(source)), " Keep me\n")
    }
}
