import Foundation
@testable import AirshipMobileCore

@MainActor
private final class AlertFeed {
    let clock = LockedBox(0.0)
    let status = LockedBox(statusFixture)
    let inbox = LockedBox(#"{"decisions":[]}"#)
    let transport: RecordingTransport
    let store: MobileStore

    init() {
        let transport = RecordingTransport { [status, inbox] request in
            if request.url?.lastPathComponent == "decisions" { return reply(request, payload: inbox.get()) }
            guard !status.get().isEmpty else { throw URLError(.notConnectedToInternet) }
            return reply(request, payload: status.get())
        }
        self.transport = transport
        store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false) { transport }
        store.alertClock = { [clock] in clock.get() }
    }

    func connect() async {
        await store.connect(serverURL: "https://controller.example", token: "synthetic-secret")
    }

    func frame(_ seconds: Double, _ payload: String? = nil) async {
        clock.set(seconds)
        if let payload { status.set(payload) }
        await store.refresh()
    }

    func host(_ events: String = "", free: Int = 30, activity: String = "working", start: Int = 1) -> String {
        """
        {"hosts":[{"id":"workshop","reachable":true,"events":[\(events)],"metrics":{"mem_free_pct":\(free)},
        "units":[{"name":"planner","role":"lane","started":\(start),"activity":"\(activity)","title":"private-title",
        "last_message":"private-output","dir":"/private-folder"}]}]}
        """
    }
}

@MainActor
struct AlertTests {
    func testTransitions() async throws {
        let feed = AlertFeed()
        let store = feed.store
        await feed.connect()
        try expectFalse(store.alertsEnabled)
        feed.inbox.set(decisionsFixture)
        let first = feed.host(#"{"seq":1,"type":"framework"}"#, free: 4, activity: "done")
        await feed.frame(1, first)
        store.alertsEnabled = true
        await feed.frame(2)
        try expectEqual(store.alerts.count, 0)
        feed.inbox.set(#"{"decisions":[]}"#)
        await feed.frame(3, feed.host(free: 15))
        let events = """
        {"seq":3,"type":"decision","key":"decision:d-123456abcdef","body":"private-body"},
        {"seq":2,"unit":"planner","type":"framework","title":"private-title","key":"private-key"},
        {"seq":2},{"seq":4,"host":"other"},{"seq":1},{"type":"blocked"}
        """
        await feed.frame(4, feed.host(events, free: 14, activity: "failed", start: 2))
        let items = store.alerts.items
        try expectEqual(items.map(\.title), ["Lane failed", "Session update", "Memory low"])
        try expectFalse(String(reflecting: store.alerts).contains("private-"))
        try expectFalse(String(reflecting: store.alerts).contains("synthetic-secret"))
        await feed.frame(5)
        feed.inbox.set(decisionsFixture)
        await feed.frame(6)
        try expectEqual(store.alerts.items, items)
        await feed.frame(7, feed.host(free: -1))
        await feed.frame(8, feed.host(free: 1, activity: "failed", start: 2))
        try expectEqual(store.alerts.items, items)
        await feed.frame(9, feed.host(activity: "done", start: 3))
        try expectEqual(store.alerts.items.first?.title, "Lane finished")
        let stale = try require(items.first)
        try expectFalse(store.open(.alert(stale.id)))
        try expectNil(store.pendingRoute)
        store.clearAlerts()
        await feed.frame(10)
        try expectEqual(store.alerts.count, 0)
    }

    func testOutages() async throws {
        let feed = AlertFeed()
        let store = feed.store
        await feed.connect()
        store.alertsEnabled = true
        let down = #"{"hosts":[{"id":"workshop","reachable":false}]}"#
        await feed.frame(1, down)
        await feed.frame(30)
        try expectEqual(store.alerts.count, 0)
        await feed.frame(31)
        await feed.frame(50)
        try expectEqual(store.alerts.items.map(\.title), ["Host not reporting"])
        try expectTrue(store.open(.alert(try require(store.alerts.items.first).id)))
        try expectEqual(store.takeRoute(for: .sessions), .host("workshop"))
        await feed.frame(51, statusFixture)
        await feed.frame(52, "")
        await feed.frame(82)
        try expectEqual(store.phase, .offline)
        try expectEqual(store.alerts.count, 0)
        await feed.frame(83, feed.host(#"{"seq":7}"#, free: 8, activity: "done"))
        try expectEqual(store.alerts.count, 0)
        await feed.frame(84, feed.host())
        await feed.frame(145, feed.host(#"{"seq":8}"#, free: 8, activity: "done"))
        await feed.frame(146)
        try expectEqual(store.alerts.count, 0)
        await feed.frame(147, feed.host())
        await feed.frame(148, feed.host(free: 12))
        try expectEqual(store.alerts.items.first?.title, "Memory low")
    }

    func testRoutes() async throws {
        let feed = AlertFeed()
        let store = feed.store
        func frame(_ seq: Int) -> String {
            let rows = ["workshop", "garden"].map { host in
                """
                {"id":"\(host)","reachable":true,"events":[{"seq":\(seq),"type":"framework","unit":"planner"}],
                 "units":[{"name":"planner","started":1}]}
                """
            }
            return "{\"hosts\":[\(rows.joined(separator: ","))]}"
        }
        feed.status.set(frame(1))
        await feed.connect()
        store.alertsEnabled = true
        let target = try UnitReference(host: "garden", unit: "planner")
        let draft = WriteKey.send(try require(store.conversation(for: target)))
        let ref = try DecisionReference(host: "workshop", decisionID: "d-123456abcdef")
        store.setDraft("still typing", for: draft)
        store.setDraft("my reply", for: .answer(ref))
        feed.inbox.set(decisionsFixture)
        await feed.frame(1, frame(2))
        await feed.frame(2)
        try expectEqual(store.tab, .sessions)
        try expectNil(store.pendingRoute)
        try expectEqual(store.alerts.count, 3)
        let ask = try require(store.alerts.items.first { $0.route == .decision(ref) })
        try expectTrue(store.open(.alert(ask.id)))
        try expectEqual(store.tab, .needs)
        try expectNil(store.takeRoute(for: .sessions))
        try expectEqual(store.takeRoute(for: .needs), .decision(ref))
        try expectNil(store.takeRoute(for: .needs))
        try expectFalse(store.open(.alert(ask.id)))
        let session = try require(store.alerts.items.first { $0.host == "garden" })
        try expectTrue(store.open(.alert(session.id)))
        try expectEqual(store.tab, .sessions)
        guard case .session(let link) = store.takeRoute(for: .sessions) else { try fail("Missing session") }
        try expectEqual(link.target, target)
        try expectEqual(store.draft(for: draft), "still typing")
        try expectEqual(store.draft(for: .answer(ref)), "my reply")
        try expectEqual(store.alerts.count, 1)
        try expectEqual(store.alerts.count, store.alerts.items.count)
        let needs = store.inbox(matching: "")
        try expectEqual(store.needsCount, needs.asks.count + needs.proposals.count + needs.blocked.count)
        let decision = try require(store.quickLinks(matching: "limit").first)
        feed.inbox.set(#"{"decisions":[]}"#)
        await feed.frame(3, feed.host())
        try expectFalse(store.open(.link(decision)))
        try expectNil(store.pendingRoute)
    }

    func testEventRoutes() async throws {
        let feed = AlertFeed()
        let store = feed.store
        await feed.connect()
        store.alertsEnabled = true
        let events = """
        {"seq":2,"type":"blocked","unit":"planner","body":"private-prompt"},
        {"seq":1,"type":"decision","key":"decision:d-123456abcdef","unit":"planner"}
        """
        await feed.frame(1, feed.host(events, activity: "needs_you"))
        await feed.frame(2)
        feed.inbox.set(decisionsFixture)
        await feed.frame(3)
        try expectEqual(store.alerts.items.map(\.title), ["New decision", "Session needs attention"])
        let decision = try require(store.alerts.items.first)
        let blocker = try require(store.alerts.items.last)
        try expectTrue(store.open(.alert(decision.id)))
        try expectEqual(store.takeRoute(for: .needs), .decision(try require(store.decisions.first?.reference)))
        try expectTrue(store.open(.alert(blocker.id)))
        guard case .blocker(let link) = store.takeRoute(for: .needs) else { try fail("Missing blocker") }
        try expectEqual(link.target.id, "workshop:planner")
        try expectEqual(store.alerts.count, 0)
        await feed.frame(4)
        try expectEqual(store.alerts.count, 0)
    }

    func testLifetime() async throws {
        let feed = AlertFeed()
        let store = feed.store
        await feed.connect()
        store.alertsEnabled = true
        await feed.frame(1, feed.host(#"{"seq":1}"#))
        let oldest = try require(store.alerts.items.first)
        let burst = (2...40).map { "{\"seq\":\($0)}" }.joined(separator: ",")
        await feed.frame(2, feed.host(burst))
        let items = store.alerts.items
        try expectEqual(items.count, 32)
        try expectFalse(store.open(.alert(oldest.id)))
        await feed.frame(3)
        try expectEqual(store.alerts.items, items)
        let count = await feed.transport.requests.count
        store.setForeground(false)
        feed.inbox.set(decisionsFixture)
        await feed.frame(4, feed.host(#"{"seq":41}"#, free: 4, activity: "done"))
        try expectFalse(store.open(.alert(try require(items.first).id)))
        try expectEqual(await feed.transport.requests.count, count)
        store.setForeground(true)
        try await eventually { store.phase == .online && !store.isRefreshing }
        await feed.frame(5)
        try expectEqual(store.alerts.items, items)
        let oldLink = try require(store.quickLinks(matching: "New Thread").first)
        store.disconnect()
        try expectFalse(store.alertsEnabled)
        try expectEqual(store.alerts.count, 0)
        await feed.connect()
        store.alertsEnabled = true
        try expectFalse(store.open(.link(oldLink)))
        try expectFalse(store.open(.alert(try require(items.first).id)))
        await feed.frame(6, feed.host(#"{"seq":42}"#))
        try expectEqual(store.alerts.count, 1)
        store.alertsEnabled = false
        try expectEqual(store.alerts.count, 0)
    }

    func testSwitcher() async throws {
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false)
        await store.startDemo()
        for (text, route) in [
            ("workshop", MobileRoute.host("workshop")), ("new thread", .newThread),
            ("flag", .decision(try DecisionReference(host: "workshop", decisionID: "d-a1b2c3d4e5f6"))),
            ("garden layout", .archive(host: "workshop", id: "h-000000000001"))
        ] {
            let item = try require(store.quickLinks(matching: text).first { $0.id == route })
            try expectTrue(store.open(.link(item)))
            try expectEqual(store.tab, route.tab)
            try expectEqual(store.takeRoute(for: route.tab), route)
        }
        let match = try require(store.quickLinks(matching: "Search experience").first)
        guard case .session(let link) = match.id else { try fail("Missing session") }
        try expectEqual(link.target.id, "workshop:planner")
        try expectTrue(store.quickLinks(matching: "no-such-title").isEmpty)
    }
}
