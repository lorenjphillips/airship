import Foundation
@testable import AirshipMobileCore

private struct WorkflowBridge: Sendable {
    let enabled: Bool
    let demo = DemoTransport()
    let gate = GatedTransport()
    let burst = LockedBox(false)
    let history = (0..<600).map { "Update \($0)" }

    func respond(_ request: URLRequest) async throws -> HTTPResult {
        let url = try require(request.url)
        let query = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems
        func field(_ name: String) -> String? { query?.first { $0.name == name }?.value }
        if url.path == "/v1/peek", let target = field("target"), target.hasPrefix("workshop:sample-") {
            return reply(request, payload: #"{"unit":"\#(target)","lines":["Output"]}"#)
        }
        var forwarded = request
        if url.path == "/v1/conversation/send" {
            forwarded.url = url.deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("send")
        }
        let result = try await demo.data(for: forwarded)
        switch url.path {
        case "/v1/status":
            var status = try JSONDecoder().decode(Envelope<StatusData>.self, from: result.data)
            status.mobile_capabilities = enabled ? MobileCapability.allCases : nil
            status.ok = false
            status.error = WireError(kind: "partial", message: "Host unavailable (demo-only)",
                                     details: .init(hosts: ["build-box": WireError(kind: "unreachable")]))
            var hosts = try require(status.data?.hosts)
            let failed = try require(hosts.firstIndex { $0.id == "build-box" })
            let live = try require(hosts.firstIndex { $0.id == "workshop" })
            hosts[failed].error = nil
            hosts[live].units?.append(contentsOf: (1...10).map { UnitStatus(name: "sample-\($0)") })
            if burst.get() {
                hosts[live].events = (1...40).map { HostEvent(seq: $0, type: "framework", unit: "build-search") }
            }
            status.data?.hosts = hosts
            _ = try await gate.data(for: request)
            return HTTPResult(data: try JSONEncoder().encode(status), response: result.response)
        case "/v1/transcript":
            var envelope = try JSONDecoder().decode(Envelope<TranscriptPage>.self, from: result.data)
            guard envelope.data?.unit == "build-search", field("after") == nil else { return result }
            let end = field("before").flatMap(Int.init) ?? history.count
            try expectTrue((1...history.count).contains(end))
            let start = max(0, end - 40)
            envelope.data?.events = (start..<end).map { TranscriptEvent(id: "e\($0)", kind: "assistant", text: history[$0]) }
            envelope.data?.before = start > 0 ? String(start) : nil
            return HTTPResult(data: try JSONEncoder().encode(envelope), response: result.response)
        case "/v1/peek":
            var envelope = try JSONDecoder().decode(Envelope<PeekData>.self, from: result.data)
            let lines = history + (envelope.data?.lines ?? [])
            envelope.data?.lines = Array(lines.suffix(100))
            return HTTPResult(data: try JSONEncoder().encode(envelope), response: result.response)
        case "/v1/conversation/send", "/v1/send":
            _ = try await gate.data(for: request)
            let response = try require(HTTPURLResponse(url: url, statusCode: result.response.statusCode, httpVersion: nil, headerFields: nil))
            return HTTPResult(data: result.data, response: response)
        default: return result
        }
    }
}

@MainActor
struct WorkflowTests {
    let enabled: Bool

    func run() async throws {
        let bridge = WorkflowBridge(enabled: enabled)
        let transport = RecordingTransport { try await bridge.respond($0) }
        let replacement = RecordingTransport()
        let factory = TransportQueue([transport, transport, replacement])
        let credentials = MemoryCredentials()
        let store = MobileStore(credentials: credentials, automaticallyPoll: false) { factory.next() }
        await store.connect(serverURL: "https://demo.invalid", token: "demo-only")
        try expectEqual(store.phase, .online)
        try expectEqual(store.guidance, .partial)
        try expectEqual(store.capabilities, enabled ? Set(MobileCapability.allCases) : [])
        try expectEqual(store.host("build-box")?.error?.kind, "unreachable")
        try expectTrue(try require(store.notices.first).contains("Host unavailable"))
        try expectFalse(store.notices.joined().contains("demo-only"))
        try expectFalse(store.connectionDiagnostics.contains("demo-only"))
        try expectEqual(credentials.saves, 1)
        try await eventually { !store.warmingCatalog }

        var list = SessionListState()
        list.query = "review-ui"
        let group = try require(list.sections(in: store.directory).first)
        try expectEqual(list.visible(group.sessions).map(\.id.unit), ["planner", "build-search", "review-ui"])
        let lane = try require(store.directory.session(named: "build-search", on: "workshop"))
        let detached = try require(store.directory.sections.last?.lanes.first?.id)
        try expectEqual(detached.host, "build-box")
        try expectFalse(store.canSend(detached))
        try await startThread(store)
        try await checkCaches(store)

        store.alertsEnabled = true
        await store.refresh()
        bridge.burst.set(true)
        await store.refresh()
        try expectEqual(store.alerts.count, 32)
        let alert = try require(store.alerts.items.first)
        try expectTrue(store.open(.alert(alert.id)))
        guard case .session(let link) = store.takeRoute(for: .sessions) else { try fail("Missing session route") }
        try expectEqual(link.target, lane)
        let owner = UUID()
        await store.selectUnit(link.target, owner: owner)
        let source = try require(store.conversation(for: lane))
        try await chat(store, source, owner)
        store.unselectUnit(lane, owner: owner)
        try await inboxAndHistory(store)
        try expectEqual(store.alerts.count, 31)
        try expectFalse(String(reflecting: store.alerts).contains("demo-only"))

        await store.selectUnit(lane, owner: owner)
        store.takeOver(source)
        try await suspendDuringSend(store, source, transport, bridge.gate)
        await bridge.demo.setOffline(true)
        await store.refresh()
        try expectEqual(store.phase, .offline)
        try expectFalse(store.canSend(lane))
        try expectEqual(store.draft(for: .send(source)), "Review once")
        await bridge.demo.setOffline(false)
        await store.refresh()
        try await eventually { store.reads.loading.isEmpty }
        try expectEqual(store.phase, .online)
        try expectTrue(store.writeStates[.send(source)]?.isUncertain == true)
        try await replace(store, bridge.gate)
        try checkTraffic(await transport.requests)
        let fresh = await replacement.requests
        try expectEqual(fresh.compactMap { $0.url?.path }.sorted(), ["/v1/decisions", "/v1/status"])
        for request in fresh {
            try checkCredentials(request, host: "next.invalid", token: "next-only")
        }
        store.disconnect()
        try expectTrue(replacement.cancelled.get())
        try expectEqual(store.phase, .disconnected)
        try expectTrue(store.hosts.isEmpty && store.decisions.isEmpty && store.drafts.isEmpty)
        try expectNil(credentials.value)
        try expectEqual(credentials.removals, 1)
    }

    private func startThread(_ store: MobileStore) async throws {
        store.editThread(.folder(LaunchFolder(host: "workshop", path: "/demo/Garden")))
        store.editThread(.prompt("Check the layout"))
        store.reviewStart()
        guard enabled else {
            try expectNil(store.startReview)
            try expectEqual(store.availability(of: .start), .unsupported)
            return
        }
        let review = try require(store.startReview)
        await store.confirmStart(review)
        let target = try require(store.takeStartedThread())
        let owner = UUID()
        await store.selectUnit(target, owner: owner)
        try expectEqual(store.timeline.events.first?.text, "Check the layout")
        store.unselectUnit(target, owner: owner)
    }

    private func checkCaches(_ store: MobileStore) async throws {
        for index in 1...10 {
            let target = try require(store.directory.session(named: "sample-\(index)", on: "workshop"))
            await store.loadOutput(target)
            try expectEqual(store.outputs[target]?.lines, ["Output"])
            try expectTrue(store.outputs.count <= 8)
        }
        try expectEqual(Set(store.outputs.keys.map(\.unit)), Set((3...10).map { "sample-\($0)" }))
        await store.refreshReport("build-box")
        try expectNil(store.reports["build-box"])
        await store.refreshReport("workshop")
        if enabled {
            let report = try require(store.reports["workshop"])
            try expectEqual(report.accounts?.first?.limits.first?.reading(at: Date()).percent, 86)
            try expectEqual(report.providers?.first?.choices.count, 1)
        } else { try expectTrue(store.reports.isEmpty) }
    }

    private func chat(_ store: MobileStore, _ source: ConversationReference, _ owner: UUID) async throws {
        let lane = source.target
        if enabled {
            try expectEqual(store.timeline.events.last?.id, "e599")
            for _ in 1...14 {
                await store.loadEarlier(anchor: try require(store.timeline.events.first?.id))
                try expectNil(store.timelineError)
                try expectTrue(store.timeline.events.count <= 400 && store.timeline.eventBytes <= 4 * 1024 * 1024)
            }
            try expectEqual(store.timeline.events.map(\.id), (0..<400).map { "e\($0)" })
            await store.jumpToLatest()
            try expectEqual(store.timeline.events.last?.id, "e599")
        } else {
            try expectNil(store.timelineTarget)
            try expectEqual(store.outputs[lane]?.lines?.count, 100)
            try expectTrue(store.outputs[lane]?.lines?.contains("Update 599") == true)
        }
        try expectFalse(store.canSend(lane))
        store.takeOver(source)
        try expectTrue(await store.send(to: source, text: "Check colors"))
        await store.selectUnit(lane, owner: owner)
        if enabled { try expectEqual(store.timeline.events.last?.text, "Queued · Check colors") }
        else { try expectTrue(store.outputs[lane]?.lines?.contains("> Check colors") == true) }
        await store.refresh()
        let row = try require(store.queue(for: lane).first { $0.text == "Check colors" })
        try expectEqual(row.canEdit, enabled)
        try expectEqual(await store.changeQueue(row, .edit("Check contrast")), enabled)
        let review = store.reviewInterrupt(source, owner: owner)
        if enabled {
            try expectTrue(store.queue(for: lane).contains { $0.text == "Check contrast" })
            try expectTrue(await store.interrupt(try require(review)))
            try expectEqual(store.unit(lane)?.activity, "idle")
        } else { try expectNil(review) }
    }

    private func inboxAndHistory(_ store: MobileStore) async throws {
        let ask = try require(store.inbox(matching: "flag").asks.first?.reference)
        try expectTrue(await store.answer(ask, text: "Keep the flag"))
        await store.refresh()
        try expectNil(store.decision(ask))
        await store.loadHistory(on: "workshop")
        try expectEqual(store.history(on: "workshop").count, enabled ? 5 : 4)
        let row = try require(store.history(on: "workshop", matching: "Garden layout").first)
        let review = store.reviewResume(row, name: "garden")
        if enabled {
            let confirmed = try require(review)
            await store.confirmResume(confirmed)
            try expectEqual(store.takeResumedThread(confirmed)?.unit, "garden")
        } else { try expectNil(review) }
    }

    private func suspendDuringSend(_ store: MobileStore, _ source: ConversationReference,
                                   _ transport: RecordingTransport, _ gate: GatedTransport) async throws {
        let key = WriteKey.send(source)
        let text = "Review once"
        store.setDraft(text, for: key)
        try expectTrue(store.canSubmit(source))
        try await eventually { store.reads.loading.isEmpty }
        await gate.hold("send")
        let pending = Task { await store.send(to: source, text: text) }
        await gate.waitFor("send")
        let count = await transport.requests.count
        store.setForeground(false)
        try expectEqual(store.phase, .paused)
        try expectTrue(store.writeStates[key]?.isUncertain == true)
        await store.refresh()
        await store.refreshReport("workshop")
        await store.loadHistory(on: "workshop")
        await store.loadOutput(source.target)
        await store.jumpToLatest()
        try expectFalse(await store.send(to: source, text: text))
        try expectEqual(await transport.requests.count, count)
        store.setForeground(true)
        try await eventually { store.phase == .online && !store.isRefreshing && store.reads.loading.isEmpty }
        try await gate.release("send")
        try expectFalse(await pending.value)
        store.takeOver(source)
        try expectTrue(store.writeStates[key]?.isUncertain == true)
        try expectEqual(store.draft(for: key), text)
        try expectFalse(await store.send(to: source, text: text))
        await store.refresh()
        try await eventually { store.reads.loading.isEmpty }
    }

    private func replace(_ store: MobileStore, _ gate: GatedTransport) async throws {
        let old = try require(store.quickLinks(matching: "review-ui").first)
        await gate.hold("status")
        let refresh = Task { await store.refresh() }
        await gate.waitFor("status")
        await store.connect(serverURL: "https://next.invalid", token: "next-only")
        try await gate.release("status")
        await refresh.value
        try expectEqual(store.phase, .online)
        try expectEqual(store.originLabel, "next.invalid")
        try expectEqual(store.hosts.count, 1)
        try expectFalse(store.open(.link(old)))
        try expectTrue(store.capabilities.isEmpty && store.writeStates.isEmpty && store.drafts.isEmpty)
        try expectTrue(store.timeline.events.isEmpty && store.outputs.isEmpty && store.reports.isEmpty)
        try expectTrue(store.alerts.items.isEmpty && !store.alertsEnabled && store.threadDraft.pristine)
        try expectNil(store.historyPage)
    }

    private func checkCredentials(_ request: URLRequest, host: String, token: String) throws {
        let url = try require(request.url)
        try expectEqual(url.scheme, "https")
        try expectEqual(url.host, host)
        try expectNil(url.port)
        try expectTrue(request.value(forHTTPHeaderField: "Authorization") == "Bearer " + token)
        var stripped = request
        stripped.setValue(nil, forHTTPHeaderField: "Authorization")
        for secret in ["demo-only", "next-only"] {
            try expectFalse(url.absoluteString.contains(secret))
            try expectFalse(String(reflecting: stripped.allHTTPHeaderFields).contains(secret))
            try expectFalse(String(decoding: request.httpBody ?? Data(), as: UTF8.self).contains(secret))
        }
    }

    private func checkTraffic(_ requests: [URLRequest]) throws {
        let send = enabled ? "/v1/conversation/send" : "/v1/send"
        let posts = requests.filter { $0.httpMethod == "POST" }
        let writes = enabled ? ["/v1/start", send, "/v1/queue/edit", "/v1/interrupt", "/v1/answer", "/v1/history/resume", send]
                             : [send, "/v1/answer", send]
        try expectEqual(posts.compactMap { $0.url?.path }, writes)
        if !enabled {
            try expectEqual(Set(requests.compactMap { $0.url?.path }), ["/v1/status", "/v1/decisions", "/v1/peek", send, "/v1/answer"])
        }
        for request in requests {
            try checkCredentials(request, host: "demo.invalid", token: "demo-only")
        }
        for (request, text) in zip(posts.filter({ $0.url?.path == send }), ["Check colors", "Review once"]) {
            let fields = try JSONDecoder().decode([String:String].self, from: require(request.httpBody))
            try expectEqual(fields["text"], text)
            try expectEqual(fields["conversation_revision"], enabled ? "2" : nil)
            try expectEqual(fields["launch_id"], enabled ? "0123456789abcdef0123456789abcdef" : nil)
        }
    }
}
