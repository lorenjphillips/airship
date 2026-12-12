import Foundation
@testable import AirshipMobileCore

@MainActor
struct PhoneSettingsTests {
    func testPreferences() async throws {
        var writes: [String] = []
        let preferences = PhonePreferences(stored: "unexpected") { writes.append($0) }
        try expectEqual(preferences.appearance, .system)
        try expectEqual(PhonePreferences().appearance, .system)
        preferences.appearance = .dark
        let restored = PhonePreferences(stored: writes.last) { writes.append($0) }
        try expectEqual(restored.appearance, .dark)

        let credentials = MemoryCredentials()
        let transport = RecordingTransport()
        let queue = TransportQueue([transport, RecordingTransport()])
        let store = MobileStore(credentials: credentials, automaticallyPoll: false,
                                preferences: restored, transportFactory: { queue.next() })
        try expectEqual(store.guidance, .setup)
        await store.connect(serverURL: "https://controller.example", token: "saved-token")
        try expectFalse(store.alertsEnabled)
        store.alertsEnabled = true
        try expectTrue(store.alerts.enabled)
        let saved = try require(credentials.value)
        store.setDraft("private", for: .start)
        await store.startDemo()
        try expectTrue(transport.cancelled.get())
        try expectFalse(store.alertsEnabled)
        store.alertsEnabled = true
        try expectTrue(store.drafts.isEmpty)
        try expectEqual(store.preferences.appearance, .system)
        store.preferences.appearance = .light
        try expectEqual(writes, ["dark"])
        await store.restore()
        store.forgetSavedConnection()
        await store.connect(serverURL: "https://another.example", token: "ignored")
        try expectTrue(store.isDemo)
        await store.setDemoOffline(true)
        try expectEqual(store.guidance, .demoOffline)
        await store.setDemoOffline(false)
        try expectEqual(store.phase, .online)
        store.disconnect()
        try expectFalse(store.alertsEnabled)
        try expectEqual(store.guidance, .saved)
        try expectEqual(store.preferences.appearance, .dark)
        try expectEqual(credentials.value, saved)
        try expectEqual(credentials.saves, 1)
        try expectEqual(credentials.loads + credentials.removals, 0)
        await store.startDemo()
        try expectEqual(store.preferences.appearance, .system)
        store.disconnect()
        await store.restore()
        try expectFalse(store.alertsEnabled)
        try expectEqual(store.originLabel, "controller.example")
        try expectEqual(store.phase, .online)
        store.disconnect()
        try expectEqual(store.preferences.appearance, .dark)
        try expectEqual(writes, ["dark"])
    }

    func testRecovery() async throws {
        let credentials = MemoryCredentials()
        let saved = try Connection(serverURL: "https://private.example", token: "expired-token")
        credentials.value = saved
        let refused = RecordingTransport { request in
            reply(request, ok: false, status: 401, error: #"{"message":"expired-token /private/refusal"}"#)
        }
        let expired = LockedBox(false)
        let replacement = RecordingTransport { request in
            if expired.get() { return reply(request, ok: false, status: 403, error: #"{"message":"token refused"}"#) }
            return statusReply(request)
        }
        let queue = TransportQueue([refused, replacement])
        let store = MobileStore(credentials: credentials, automaticallyPoll: false, transportFactory: { queue.next() })
        await store.restore()
        try expectEqual(store.guidance, .refused)
        try expectFalse(store.isEstablished)
        try expectEqual(store.originLabel, "")
        try expectTrue(store.hasSavedConnection)
        try expectEqual(credentials.value, saved)
        try expectTrue(store.connectionDiagnostics.contains("unauthorized"))
        try expectFalse(store.connectionDiagnostics.contains("expired-token"))
        try expectFalse(store.connectionDiagnostics.contains("/private"))
        await store.connect(serverURL: saved.origin.absoluteString, token: "replacement")
        try expectNil(store.guidance)
        try expectEqual(credentials.saves, 1)
        try expectTrue(credentials.value != saved)
        store.setDraft("local text", for: .start)
        store.editSearch("search text")
        expired.set(true)
        await store.refresh()
        try expectEqual(store.guidance, .refused)
        try expectEqual(store.phase, .offline)
        try expectEqual(store.draft(for: .start), "local text")
        try expectTrue(store.hasSavedConnection)
        credentials.failRemove = true
        store.disconnect()
        try expectEqual(store.guidance, .credentials)
        try expectTrue(store.hasSavedConnection)
        try expectEqual(store.phase, .disconnected)
        try expectTrue(store.originLabel.isEmpty && store.hosts.isEmpty && store.decisions.isEmpty)
        try expectTrue(store.drafts.isEmpty && store.search.query.isEmpty)
        try expectTrue(store.capabilities.isEmpty && store.writeStates.isEmpty)
        try expectNil(store.lastUpdated)
        try expectNil(store.client)
        credentials.failRemove = false
        store.forgetSavedConnection()
        try expectEqual(credentials.removals, 2)
        try expectNil(credentials.value)
        try expectFalse(store.hasSavedConnection)
        try expectEqual(store.guidance, .setup)
    }

    func testBridgeAccess() async throws {
        let frame = LockedBox(0)
        let transport = RecordingTransport { request in
            guard request.url?.lastPathComponent == "status" else { return statusReply(request) }
            switch frame.get() {
            case 0: return reply(request, payload: #"{"hosts":[]}"#)
            case 1: return reply(request, payload: statusFixture, groups: #"["usage","transcript","unknown"]"#)
            case 2: throw URLError(.notConnectedToInternet)
            default: return reply(request, payload: statusFixture, groups: #"["providers"]"#)
            }
        }
        let credentials = MemoryCredentials()
        let store = MobileStore(credentials: credentials, automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-token")
        try expectEqual(store.guidance, .empty)
        try expectTrue(store.bridgeSummary.contains("Basic access"))
        try expectEqual(store.bridgeFeatures.count, MobileCapability.allCases.count)
        try expectEqual(Set(store.bridgeFeatures.map(\.title)).count, MobileCapability.allCases.count)
        try expectTrue(store.bridgeFeatures.allSatisfy { $0.state == .unsupported })
        frame.set(1)
        await store.refresh()
        try expectNil(store.guidance)
        try expectEqual(store.bridgeFeatures.filter { $0.state == .available }.map(\.id), [.transcript, .usage])
        store.setDraft("keep this", for: .start)
        frame.set(2)
        await store.refresh()
        try expectEqual(store.guidance, .offline)
        try expectEqual(store.bridgeFeatures.filter { $0.state == .stale }.map(\.id), [.transcript, .usage])
        try expectTrue(store.bridgeSummary.contains("Last known"))
        frame.set(3)
        await store.refresh()
        try expectEqual(store.phase, .online)
        try expectNil(store.guidance)
        try expectEqual(store.bridgeFeatures.filter { $0.state == .available }.map(\.id), [.providers])
        try expectEqual(store.draft(for: .start), "keep this")
        try expectEqual(credentials.saves, 1)
        try expectTrue(await transport.requests.allSatisfy { $0.httpMethod == "GET" })
        store.disconnect()
        try expectTrue(store.capabilities.isEmpty)
    }

    func testDiagnostics() async throws {
        let transport = RecordingTransport { request in
            guard request.url?.lastPathComponent == "status" else { return statusReply(request) }
            let payload = #"{"hosts":[{"id":"workshop","label":"private-label","reachable":false,"error":{"message":"/private/runtime secret-body"},"units":[{"name":"sensitive","cwd":"/private/project"}]}]}"#
            return reply(request, payload: payload, groups: #"["usage","transcript","secret-extension"]"#,
                         warnings: #"[{"message":"secret-warning","hint":"Bearer transcript"}]"#)
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://private.example", token: "transcript")
        try expectEqual(store.guidance, .partial)
        try expectFalse(store.decisions.isEmpty)
        try expectFalse(store.notices.isEmpty)
        store.setDraft("secret-draft", for: .start)
        for active in [true, false] {
            store.setForeground(active)
            let report = store.connectionDiagnostics
            try expectTrue(report.contains("usage"))
            try expectTrue(report.contains("unavailable 1"))
            try expectTrue(report.contains(MobileStore.phoneVersion))
            for excluded in ["transcript", "Bearer", "private", "workshop", "secret", "sensitive", "Keep the limit?"] {
                try expectFalse(report.contains(excluded))
            }
        }
        store.disconnect()
        try expectFalse(store.connectionDiagnostics.contains("usage"))
        try expectTrue(store.connectionDiagnostics.contains("Disconnected"))
    }
}
