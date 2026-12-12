import Foundation
@testable import AirshipMobileCore

let statusFixture = #"{"hosts":[{"id":"workshop","label":"Workshop","reachable":true,"permissions":{"mode":"ask"},"units":[{"name":"planner","activity":"working"}]}]}"#
let decisionsFixture = #"{"decisions":[{"id":"d-123456abcdef","host":"workshop","status":"open","question":"Keep the limit?","recommendation":" Keep the exact limit. ","options":[" Increase it. "]}]}"#

func statusReply(_ request: URLRequest) -> HTTPResult {
    switch request.url!.lastPathComponent {
    case "status": return reply(request, payload: statusFixture)
    case "decisions": return reply(request, payload: decisionsFixture)
    case "peek": return reply(request, payload: #"{"lines":["Recent output"]}"#)
    case "send": return reply(request, payload: #"{"result":"sent"}"#)
    case "answer": return reply(request, payload: #"{"delivery":"queued","decision":{"id":"d-123456abcdef","host":"workshop","status":"answered"}}"#)
    default: return reply(request)
    }
}

@MainActor
final class MemoryCredentials: CredentialStore {
    var value: Connection?
    var saves = 0, removals = 0, loads = 0
    var failSave = false, failRemove = false
    func load() throws -> Connection? { loads += 1; return value }
    func save(_ connection: Connection) throws {
        if failSave { throw MobileError(.credentials, "Save refused") }
        saves += 1
        value = connection
    }
    func remove() throws {
        removals += 1
        if failRemove { throw MobileError(.credentials, "Removal refused") }
        value = nil
    }
}

final class TransportQueue: @unchecked Sendable {
    private let lock = NSLock()
    private var transports: [any HTTPTransport]
    init(_ transports: [any HTTPTransport]) { self.transports = transports }
    func next() -> any HTTPTransport { lock.withLock { transports.removeFirst() } }
}

actor GatedTransport: HTTPTransport {
    private var held: Set<String> = []
    private var pending: [String: (URLRequest, CheckedContinuation<HTTPResult, any Error>)] = [:]
    private var waiters: [String: CheckedContinuation<Void, Never>] = [:]
    private(set) var requests: [URLRequest] = []
    nonisolated let cancelled = LockedBox(false)

    func hold(_ route: String) { held.insert(route) }
    func data(for request: URLRequest) async throws -> HTTPResult {
        requests.append(request)
        let route = request.url!.lastPathComponent
        if held.remove(route) != nil {
            return try await withCheckedThrowingContinuation { continuation in
                pending[route] = (request, continuation)
                waiters.removeValue(forKey: route)?.resume()
            }
        }
        return statusReply(request)
    }
    func waitFor(_ route: String) async {
        if pending[route] != nil { return }
        await withCheckedContinuation { waiters[route] = $0 }
    }
    func release(_ route: String, payload: String? = nil, failure: Bool = false) throws {
        guard let (request, continuation) = pending.removeValue(forKey: route) else { throw CheckFailure("No pending \(route) request") }
        if failure { continuation.resume(throwing: URLError(.networkConnectionLost)) }
        else { continuation.resume(returning: payload.map { reply(request, payload: $0) } ?? statusReply(request)) }
    }
    nonisolated func cancel() { cancelled.set(true) }
}

@MainActor
func eventually(_ condition: () -> Bool) async throws {
    let deadline = ContinuousClock.now + .seconds(2)
    while !condition(), ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(1)) }
    try expectTrue(condition())
}

@MainActor
final class StoreTests {
    let unit = try! UnitReference(host: "workshop", unit: "planner")
    var conversation: ConversationReference { ConversationReference(unit, status: UnitStatus()) }
    let decision = try! DecisionReference(host: "workshop", decisionID: "d-123456abcdef")

    func testDemoDoesNotReadOrWriteCredentialsAndRetainsOfflineSnapshot() async throws {
        let credentials = MemoryCredentials()
        let store = MobileStore(credentials: credentials, automaticallyPoll: false)
        await store.startDemo()
        try expectEqual(store.phase, .online)
        try expectTrue(store.canSend(unit))
        let updated = store.lastUpdated
        await store.setDemoOffline(true)
        try expectEqual(store.phase, .offline)
        try expectEqual(store.hosts.count, 2)
        try expectEqual(store.lastUpdated, updated)
        try expectFalse(store.canSend(unit))
        await store.setDemoOffline(false)
        try expectEqual(store.phase, .online)
        store.disconnect()
        try expectEqual(credentials.loads + credentials.saves + credentials.removals, 0)
        try expectTrue(store.hosts.isEmpty)
        try expectTrue(store.outputs.isEmpty)
    }

    func testConnectFailureAndCredentialFailureDoNotEstablishConnection() async throws {
        let credentials = MemoryCredentials()
        let offline = RecordingTransport { _ in throw URLError(.notConnectedToInternet) }
        let rejected = MobileStore(credentials: credentials, automaticallyPoll: false, transportFactory: { offline })
        await rejected.connect(serverURL: "https://controller.example", token: "fixture-secret")
        try expectFalse(rejected.isEstablished)
        try expectEqual(rejected.phase, .disconnected)
        try expectEqual(credentials.saves, 0)
        try expectTrue(offline.cancelled.get())
        let online = RecordingTransport { statusReply($0) }
        credentials.failSave = true
        let unsaved = MobileStore(credentials: credentials, automaticallyPoll: false, transportFactory: { online })
        await unsaved.connect(serverURL: "https://controller.example", token: "fixture-secret")
        try expectFalse(unsaved.isEstablished)
        try expectEqual(unsaved.connectionError?.kind, .credentials)
        try expectTrue(online.cancelled.get())
    }

    func testOldConnectCannotReplaceNewConnectionOrSaveOldToken() async throws {
        let old = GatedTransport()
        await old.hold("status")
        let fresh = RecordingTransport { statusReply($0) }
        let factory = TransportQueue([old, fresh])
        let credentials = MemoryCredentials()
        let store = MobileStore(credentials: credentials, automaticallyPoll: false, transportFactory: { factory.next() })
        let first = Task { await store.connect(serverURL: "https://old.example", token: "old-secret") }
        await old.waitFor("status")
        store.disconnect()
        await store.connect(serverURL: "https://fresh.example", token: "fresh-secret")
        let generation = store.generation
        try await old.release("status", payload: #"{"hosts":[{"id":"old","label":"Old"}]}"#)
        await first.value
        try expectEqual(store.generation, generation)
        try expectEqual(store.originLabel, "fresh.example")
        try expectEqual(store.hosts.first?.id, "workshop")
        try expectEqual(credentials.saves, 1)
        try expectEqual(credentials.value?.origin.host, "fresh.example")
        try expectTrue(old.cancelled.get())
        store.disconnect()
    }

    func testDisconnectRejectsLateStatusAndOutput() async throws {
        let transport = GatedTransport()
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        await transport.hold("status")
        await transport.hold("peek")
        let refresh = Task { await store.refresh() }
        let peek = Task { await store.loadOutput(unit) }
        await transport.waitFor("status")
        await transport.waitFor("peek")
        store.disconnect()
        try await transport.release("status")
        try await transport.release("peek")
        await refresh.value
        await peek.value
        try expectEqual(store.phase, .disconnected)
        try expectTrue(store.hosts.isEmpty)
        try expectTrue(store.outputs.isEmpty)
        try expectTrue(store.outputErrors.isEmpty)
        try expectTrue(store.loadingOutputs.isEmpty)
        try expectFalse(store.isRefreshing)
    }

    func testForegroundTransitionCancelsWriteAndNeverReplaysIt() async throws {
        let first = GatedTransport()
        let resumed = RecordingTransport { statusReply($0) }
        let factory = TransportQueue([first, resumed])
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { factory.next() })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        store.setDraft("One message", for: .send(conversation))
        await first.hold("send")
        let write = Task { await store.send(to: conversation, text: "One message") }
        await first.waitFor("send")
        store.setForeground(false)
        try expectEqual(store.phase, .paused)
        try expectTrue(store.writeStates[.send(conversation)]?.isUncertain == true)
        try expectEqual(store.draft(for: .send(conversation)), "One message")
        try expectTrue(first.cancelled.get())
        try await first.release("send")
        try expectFalse(await write.value)
        store.setForeground(true)
        try await eventually { store.phase == .online }
        try expectEqual(store.draft(for: .send(conversation)), "One message")
        try expectFalse(await store.send(to: conversation, text: "One message"))
        let reads = await resumed.requests
        try expectTrue(reads.allSatisfy { $0.httpMethod == "GET" })
        store.acknowledgeUncertain(.send(conversation))
        try expectTrue(await store.send(to: conversation, text: "Explicit second message"))
        let writes = await resumed.requests.filter { $0.httpMethod == "POST" }
        try expectEqual(writes.count, 1)
        try expectEqual(store.draft(for: .send(conversation)), "One message")
        store.disconnect()
        try expectTrue(store.drafts.isEmpty)
    }

    func testCancelledReadTasksReleaseLoadingFlags() async throws {
        let transport = GatedTransport()
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        await transport.hold("status")
        let refresh = Task { await store.refresh() }
        await transport.waitFor("status")
        refresh.cancel()
        try await transport.release("status")
        await refresh.value
        try expectFalse(store.isRefreshing)
        await transport.hold("peek")
        let peek = Task { await store.loadOutput(unit) }
        await transport.waitFor("peek")
        peek.cancel()
        try await transport.release("peek")
        await peek.value
        try expectFalse(store.loadingOutputs.contains(unit))
        await store.refresh()
        try expectEqual(store.phase, .online)
        store.disconnect()
    }

    func testInboxFailureKeepsDecisionsVisibleButDisablesAnswers() async throws {
        let broken = LockedBox(false)
        let transport = RecordingTransport { request in
            if broken.get(), request.url!.lastPathComponent == "decisions" { throw URLError(.timedOut) }
            return statusReply(request)
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        try expectTrue(store.canAnswer(decision))
        broken.set(true)
        await store.refresh()
        try expectEqual(store.phase, .online)
        try expectEqual(store.decisions.count, 1)
        try expectFalse(store.canAnswer(decision))
        try expectTrue(store.canSend(unit))
        store.disconnect()
    }

    func testAnswerUsesExactRecommendationAndReportsQueuedDelivery() async throws {
        let transport = RecordingTransport { statusReply($0) }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        let text = try require(store.decisions.first?.recommendation)
        try expectTrue(await store.answer(decision, text: text))
        let posts = await transport.requests.filter { $0.httpMethod == "POST" }
        let body = try JSONDecoder().decode([String: String].self, from: require(posts.first?.httpBody))
        try expectEqual(body["text"], text)
        try expectEqual(body["host"], "workshop")
        try expectEqual(body.count, 3)
        try expectEqual(store.writeStates[.answer(decision)], .succeeded("Answer queued"))
        try expectTrue(store.decisions.isEmpty)
        store.disconnect()
    }

    func testFailedForgetClosesConnectionAndOffersExplicitRetry() async throws {
        let credentials = MemoryCredentials()
        let transport = RecordingTransport { statusReply($0) }
        let store = MobileStore(credentials: credentials, automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        credentials.failRemove = true
        store.disconnect()
        try expectFalse(store.isEstablished)
        try expectTrue(store.hosts.isEmpty)
        try expectTrue(store.hasSavedConnection)
        try expectEqual(store.connectionError?.kind, .credentials)
        credentials.failRemove = false
        store.forgetSavedConnection()
        try expectFalse(store.hasSavedConnection)
        try expectNil(store.connectionError)
    }

    func testOlderInboxReadCannotResurrectAcknowledgedAnswer() async throws {
        let transport = GatedTransport()
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        await transport.hold("decisions")
        let refresh = Task { await store.refresh() }
        await transport.waitFor("decisions")
        try expectTrue(await store.answer(decision, text: "Keep the limit."))
        try await transport.release("decisions")
        await refresh.value
        try expectTrue(store.decisions.isEmpty)
        try expectFalse(store.canAnswer(decision))
        store.disconnect()
    }

    func testDuplicateSendWhilePendingIsNotSubmitted() async throws {
        let transport = GatedTransport()
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        await transport.hold("send")
        let first = Task { await store.send(to: conversation, text: "One message") }
        await transport.waitFor("send")
        try expectFalse(await store.send(to: conversation, text: "One message"))
        try await transport.release("send")
        try expectTrue(await first.value)
        let writes = await transport.requests.filter { $0.httpMethod == "POST" }
        try expectEqual(writes.count, 1)
        store.disconnect()
    }

    func testCancelledConnectDoesNotPersistCredentialsOrStayConnecting() async throws {
        let transport = GatedTransport()
        await transport.hold("status")
        let credentials = MemoryCredentials()
        let store = MobileStore(credentials: credentials, automaticallyPoll: false, transportFactory: { transport })
        let connect = Task { await store.connect(serverURL: "https://controller.example", token: "fixture-secret") }
        await transport.waitFor("status")
        connect.cancel()
        try await transport.release("status")
        await connect.value
        try expectEqual(store.phase, .disconnected)
        try expectFalse(store.isEstablished)
        try expectEqual(credentials.saves, 0)
        try expectTrue(transport.cancelled.get())
    }

    func testOldDetailCannotClearNewDetailPollingForSameSession() async throws {
        let transport = RecordingTransport { statusReply($0) }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        let oldOwner = UUID(), newOwner = UUID()
        await store.selectUnit(unit, owner: oldOwner)
        await store.selectUnit(unit, owner: newOwner)
        store.unselectUnit(unit, owner: oldOwner)
        await store.refresh()
        try await eventually { store.loadingOutputs.isEmpty }
        let count = await transport.requests.filter { $0.url?.lastPathComponent == "peek" }.count
        try expectEqual(count, 3)
        store.unselectUnit(unit, owner: newOwner)
        await store.refresh()
        let finalCount = await transport.requests.filter { $0.url?.lastPathComponent == "peek" }.count
        try expectEqual(finalCount, count)
        store.disconnect()
    }

    func testDraftsSurviveSelectionChangesAndAreScopedToConnectionAndWriteKey() async throws {
        let transport = RecordingTransport { statusReply($0) }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        let other = try UnitReference(host: "build-box", unit: unit.unit)
        let otherDecision = try DecisionReference(host: "build-box", decisionID: decision.decisionID)
        let keys: [WriteKey] = [.send(conversation), .send(ConversationReference(other, status: UnitStatus())), .answer(decision), .answer(otherDecision)]
        for (index, key) in keys.enumerated() { store.setDraft("Draft \(index)\n ", for: key) }
        let owner = UUID()
        await store.selectUnit(unit, owner: owner)
        store.unselectUnit(unit, owner: owner)
        await store.selectUnit(other, owner: UUID())
        await store.refresh()
        for (index, key) in keys.enumerated() { try expectEqual(store.draft(for: key), "Draft \(index)\n ") }
        await store.connect(serverURL: "https://replacement.example", token: "replacement-secret")
        try expectTrue(store.drafts.isEmpty)
        store.setDraft("Replacement draft", for: .send(conversation))
        await store.startDemo()
        try expectTrue(store.drafts.isEmpty)
        store.setDraft("Demo draft", for: .send(conversation))
        store.disconnect()
        try expectTrue(store.drafts.isEmpty)
    }

    func testSlowSendClearsOnlyExactSubmittedUTF8Draft() async throws {
        let transport = GatedTransport()
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        for (submitted, edited, remaining) in [("  Exact\n ", "  Exact\n ", ""), ("Earlier", "New edit", "New edit"), ("é", "e\u{301}", "e\u{301}")] {
            store.setDraft(submitted, for: .send(conversation))
            await transport.hold("send")
            let send = Task { await store.send(to: conversation, text: submitted) }
            await transport.waitFor("send")
            store.setDraft(edited, for: .send(conversation))
            try await transport.release("send")
            try expectTrue(await send.value)
            try expectEqual(Data(store.draft(for: .send(conversation)).utf8), Data(remaining.utf8))
        }
        store.disconnect()
    }

    func testSlowAnswerPreservesNewerDraftAndClearsOnlySubmittedDraft() async throws {
        for edited in [false, true] {
            let transport = GatedTransport()
            let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
            await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
            let submitted = " Answer with trailing whitespace. \n"
            store.setDraft(submitted, for: .answer(decision))
            await transport.hold("answer")
            let answer = Task { await store.answer(decision, text: submitted) }
            await transport.waitFor("answer")
            if edited { store.setDraft("Newer answer", for: .answer(decision)) }
            try await transport.release("answer")
            try expectTrue(await answer.value)
            try expectEqual(store.draft(for: .answer(decision)), edited ? "Newer answer" : "")
            try expectFalse(store.canAnswer(decision))
            store.disconnect()
        }
    }

    func testFailedAndUncertainWritesKeepDraftsAndRequireExplicitRecovery() async throws {
        let refusal = LockedBox(true)
        let transport = RecordingTransport { request in
            guard request.httpMethod == "POST" else { return statusReply(request) }
            if refusal.get() {
                return reply(request, ok: false, error: #"{"kind":"refused","code":"answer_forgery","message":"Rejected"}"#)
            }
            return reply(request)
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        for isAnswer in [false, true] {
            let key: WriteKey = isAnswer ? .answer(decision) : .send(conversation)
            let text = " Keep this exact draft. \n"
            store.setDraft(text, for: key)
            refusal.set(true)
            let rejected = isAnswer ? await store.answer(decision, text: text) : await store.send(to: conversation, text: text)
            try expectFalse(rejected)
            try expectEqual(store.writeStates[key]?.error?.kind, .server)
            try expectEqual(store.draft(for: key), text)
            refusal.set(false)
            let uncertain = isAnswer ? await store.answer(decision, text: text) : await store.send(to: conversation, text: text)
            try expectFalse(uncertain)
            try expectTrue(store.writeStates[key]?.isUncertain == true)
            try expectEqual(store.draft(for: key), text)
            try expectFalse(store.maySubmit(key))
            await store.refresh()
            try expectFalse(store.maySubmit(key))
            store.acknowledgeUncertain(key)
            try expectTrue(store.maySubmit(key))
            try expectEqual(store.draft(for: key), text)
        }
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 4)
        try expectTrue(store.canAnswer(decision))
        store.disconnect()
    }

    func testLateWriteCannotClearReplacementConnectionDraft() async throws {
        let old = GatedTransport()
        let fresh = RecordingTransport { statusReply($0) }
        let factory = TransportQueue([old, fresh])
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { factory.next() })
        await store.connect(serverURL: "https://controller.example", token: "old-secret")
        store.setDraft("Same bytes", for: .send(conversation))
        await old.hold("send")
        let send = Task { await store.send(to: conversation, text: "Same bytes") }
        await old.waitFor("send")
        await store.connect(serverURL: "https://replacement.example", token: "new-secret")
        store.setDraft("Same bytes", for: .send(conversation))
        try await old.release("send")
        try expectFalse(await send.value)
        try expectEqual(store.draft(for: .send(conversation)), "Same bytes")
        try expectNil(store.writeStates[.send(conversation)])
        store.disconnect()
    }

    func testPartialInboxRetainsFailedHostAndOnlyPausesItsAnswers() async throws {
        let partial = LockedBox(false)
        let unknownHosts = LockedBox(false)
        let healthyDecision = try DecisionReference(host: "build-box", decisionID: "d-abcdef123456")
        let healthy = #"{"id":"d-abcdef123456","host":"build-box","status":"open","question":"Healthy host question"}"#
        let transport = RecordingTransport { request in
            if request.url?.lastPathComponent == "status" {
                return reply(request, payload: #"{"hosts":[{"id":"workshop","reachable":true,"units":[{"name":"planner","activity":"working"}]},{"id":"build-box","reachable":true}]}"#)
            }
            guard request.url?.lastPathComponent == "decisions" else { return statusReply(request) }
            if !partial.get() {
                return reply(request, payload: #"{"decisions":[{"id":"d-123456abcdef","host":"workshop","status":"open"},"# + healthy + "]}")
            }
            let details = unknownHosts.get() ? "" : #", "details":{"hosts":{"workshop":{"kind":"unreachable","message":"Inbox unavailable"}}}"#
            return reply(request, payload: #"{"decisions":["# + healthy + "]}", ok: false,
                         error: #"{"kind":"partial","code":"partial","message":"Some hosts failed""# + details + "}")
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        store.setDraft("Retain answer", for: .answer(decision))
        partial.set(true)
        await store.refresh()
        try expectEqual(store.decisions.count, 2)
        try expectFalse(store.canAnswer(decision))
        try expectTrue(store.canAnswer(healthyDecision))
        try expectTrue(store.canSend(unit))
        try expectEqual(store.inboxIssue(on: unit.host)?.message, "Inbox unavailable")
        unknownHosts.set(true)
        await store.refresh()
        try expectEqual(store.decisions.count, 2)
        try expectFalse(store.canAnswer(decision))
        try expectFalse(store.canAnswer(healthyDecision))
        try expectTrue(store.inboxError != nil)
        partial.set(false)
        await store.refresh()
        try expectTrue(store.canAnswer(decision))
        try expectNil(store.inboxIssue(on: unit.host))
        try expectEqual(store.draft(for: .answer(decision)), "Retain answer")
        store.disconnect()
    }

    func testUnreachableHostKeepsCachedSessionsAndDisablesWrites() async throws {
        let transport = RecordingTransport { request in
            if request.url?.lastPathComponent == "status" {
                return reply(request, payload: #"{"hosts":[{"id":"workshop","reachable":false,"stale_s":30,"units":[{"name":"planner","activity":"working"}],"error":{"code":"unreachable","message":"Host unavailable"}},{"id":"build-box","reachable":true,"units":[{"name":"planner","activity":"working"}]}]}"#,
                             ok: false, error: #"{"kind":"partial","code":"partial","message":"Some hosts failed"}"#)
            }
            return statusReply(request)
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        try expectEqual(store.phase, .online)
        try expectTrue(store.unit(unit) != nil)
        try expectTrue(store.decision(decision) != nil)
        store.setDraft("Keep offline draft", for: .send(conversation))
        try expectFalse(store.canSend(unit))
        try expectFalse(store.canAnswer(decision))
        try expectFalse(await store.send(to: conversation, text: "Keep offline draft"))
        try expectFalse(await store.answer(decision, text: "Answer"))
        try expectEqual(store.draft(for: .send(conversation)), "Keep offline draft")
        try expectTrue(store.canSend(UnitReference(host: "build-box", unit: "planner")))
        try expectEqual(await transport.requests.filter { $0.httpMethod == "POST" }.count, 0)
        store.disconnect()
    }
}

@MainActor
extension StoreTests {
    func testCurrentUnknownAnswerRetainsDraftAndCardWithoutReplay() async throws {
        let target = try DecisionReference(host: "workshop", decisionID: "d-123456abcdef")
        for refused in [false, true] {
            let transport = RecordingTransport { request in
                if request.url!.lastPathComponent == "answer" {
                    return reply(request, payload: #"{"delivery":"unconfirmed","decision":{"host":"workshop","id":"d-123456abcdef","status":"delivery_unknown","delivery_pending":true}}"#, ok: !refused,
                        error: refused ? #"{"kind":"not_ready","code":"decision_delivery_unknown","message":"Check Terminal"}"# : nil)
                }
                return statusReply(request)
            }
            let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
            await store.connect(serverURL: "https://bridge.invalid", token: "test-secret")
            store.setDraft("Keep the limit", for: .answer(target))
            try expectFalse(await store.answer(target, text: "Keep the limit"))
            try expectEqual(store.draft(for: .answer(target)), "Keep the limit")
            try expectTrue(store.writeStates[.answer(target)]?.isUncertain == true)
            try expectTrue(store.decision(target) != nil)
            try expectFalse(store.maySubmit(.answer(target)))
            await store.refresh()
            try expectEqual(await transport.requests.filter { $0.url!.lastPathComponent == "answer" }.count, 1)
            let unknown = try JSONDecoder().decode(Decision.self, from: Data(#"{"status":"delivery_unknown","delivery_pending":true}"#.utf8))
            try expectFalse(unknown.isOpen)
            try expectEqual(unknown.deliveryLabel, "Confirming answer…")
        }
    }
}

@MainActor
extension StoreTests {
    func testQueuedAnswerCanReturnAsUnknownWithoutEnablingAnswer() async throws {
        let unknown = LockedBox(false)
        let transport = RecordingTransport { request in
            if request.url!.lastPathComponent == "decisions", unknown.get() {
                return reply(request, payload: #"{"decisions":[{"host":"workshop","id":"d-123456abcdef","status":"delivery_unknown","delivery_pending":false}]}"#)
            }
            return statusReply(request)
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://bridge.invalid", token: "test-secret")
        let target = try DecisionReference(host: "workshop", decisionID: "d-123456abcdef")
        try expectTrue(await store.answer(target, text: "Keep the limit"))
        try expectNil(store.decision(target))
        unknown.set(true)
        await store.refresh()
        try expectEqual(store.decision(target)?.deliveryLabel, "Check Terminal")
        try expectFalse(store.canAnswer(target))
        try expectFalse(await store.answer(target, text: "Again"))
        try expectEqual(await transport.requests.filter { $0.url!.lastPathComponent == "answer" }.count, 1)
    }
}
