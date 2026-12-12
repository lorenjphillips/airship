import Foundation
@testable import AirshipMobileCore

actor RecordingTransport: HTTPTransport {
    private(set) var requests: [URLRequest] = []
    let handler: @Sendable (URLRequest) async throws -> HTTPResult
    nonisolated let cancelled = LockedBox(false)
    init(_ handler: @escaping @Sendable (URLRequest) async throws -> HTTPResult = { statusReply($0) }) { self.handler = handler }
    func data(for request: URLRequest) async throws -> HTTPResult {
        requests.append(request)
        return try await handler(request)
    }
    nonisolated func cancel() { cancelled.set(true) }
}

final class LockedBox<Value>: @unchecked Sendable {
    private let lock = NSLock()
    private var value: Value
    init(_ value: Value) { self.value = value }
    func get() -> Value { lock.withLock { value } }
    func set(_ next: Value) { lock.withLock { value = next } }
}

func reply(_ request: URLRequest, payload: String = "{}", ok: Bool = true, status: Int = 200,
           error: String? = nil, command: String? = nil, schema: String = "airship/v1", url: URL? = nil,
           groups: String? = nil, warnings: String = "[]", host: String = "workshop") -> HTTPResult {
    let route = request.url!.lastPathComponent
    let command = command ?? (route == "decisions" ? "decisions ls" : route)
    let errorField = error.map { ",\"error\":\($0)" } ?? ""
    let features = groups.map { ",\"mobile_capabilities\":\($0)" } ?? ""
    let json = "{\"schema\":\"\(schema)\",\"ok\":\(ok),\"command\":\"\(command)\",\"host\":\"\(host)\",\"data\":\(payload),\"warnings\":\(warnings)\(errorField)\(features)}"
    return HTTPResult(data: Data(json.utf8), response: HTTPURLResponse(url: url ?? request.url!, statusCode: status, httpVersion: nil, headerFields: ["Content-Type": "application/json"])!)
}

@MainActor
final class ClientTests {
    func client(_ transport: any HTTPTransport) throws -> MobileClient {
        MobileClient(connection: try Connection(serverURL: "https://controller.example:9443/", token: "test-secret"), transport: transport)
    }

    func testConnectionRejectsInsecureAndAmbiguousAddresses() throws {
        for url in ["http://controller.example", "ftp://controller.example", "https://u:p@controller.example", "https://controller.example/v1", "https://controller.example?token=x", "https://controller.example#", "https://controller.example/%2e", "https://controller.example:0", "https://controller.example:65536", "https://controller.example\\@other.example", "https://control ler.example"] {
            try expectThrows(try Connection(serverURL: url, token: "test-secret"), url)
        }
        for token in ["", "has a space", "x\r\nInjected: yes", "é", String(repeating: "x", count: 4097)] {
            try expectThrows(try Connection(serverURL: "https://controller.example", token: token))
        }
        let saved = try Connection(serverURL: " https://controller.example/ ", token: "test-secret")
        try expectEqual(saved.origin.absoluteString, "https://controller.example")
        try expectFalse(String(reflecting: saved).contains("test-secret"))
        try expectEqual(try JSONDecoder().decode(Connection.self, from: JSONEncoder().encode(saved)), saved)
        try expectThrows(try JSONDecoder().decode(Connection.self, from: Data(#"{"origin":"http://controller.example","token":"test-secret"}"#.utf8)))
    }

    func testOnlyAgreedRoutesAndVerbatimBodies() async throws {
        let transport = RecordingTransport()
        let client = try client(transport)
        let unit = try UnitReference(host: "workshop", unit: "planner")
        let decision = try DecisionReference(host: "workshop", decisionID: "d-123456abcdef")
        let exact = "  Keep café\nexactly as written.  \n"
        _ = try await client.status()
        _ = try await client.decisions()
        _ = try await client.peek(unit)
        _ = try await client.send(to: unit, text: exact)
        _ = try await client.answer(decision, text: exact)
        let requests = await transport.requests
        try expectEqual(requests.map { $0.url!.path }, ["/v1/status", "/v1/decisions", "/v1/peek", "/v1/send", "/v1/answer"])
        try expectEqual(requests.map(\.httpMethod), ["GET", "GET", "GET", "POST", "POST"])
        try expectEqual(URLComponents(url: requests[2].url!, resolvingAgainstBaseURL: false)?.percentEncodedQuery, "target=workshop%3Aplanner")
        for request in requests {
            try expectEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer test-secret")
            try expectEqual(request.value(forHTTPHeaderField: "Cache-Control"), "no-store")
            try expectEqual(request.url!.scheme, "https")
            try expectTrue(request.timeoutInterval > 45)
            try expectFalse(request.url!.absoluteString.contains("test-secret"))
        }
        for request in requests.prefix(3) {
            try expectNil(request.httpBody)
            try expectNil(request.value(forHTTPHeaderField: "Content-Type"))
        }
        try expectEqual(requests.map { $0.url?.absoluteString }, [
            "https://controller.example:9443/v1/status", "https://controller.example:9443/v1/decisions",
            "https://controller.example:9443/v1/peek?target=workshop%3Aplanner",
            "https://controller.example:9443/v1/send", "https://controller.example:9443/v1/answer"
        ])
        let sendBytes = #"{"target":"workshop:planner","text":"  Keep café\nexactly as written.  \n"}"#
        let answerBytes = #"{"host":"workshop","id":"d-123456abcdef","text":"  Keep café\nexactly as written.  \n"}"#
        try expectEqual(requests[3].httpBody, Data(sendBytes.utf8))
        try expectEqual(requests[4].httpBody, Data(answerBytes.utf8))
        let send = try JSONDecoder().decode([String: String].self, from: requests[3].httpBody!)
        try expectEqual(send, ["target": "workshop:planner", "text": exact])
        let answer = try JSONDecoder().decode([String: String].self, from: requests[4].httpBody!)
        try expectEqual(answer, ["host": "workshop", "id": "d-123456abcdef", "text": exact])
    }

    func testTolerantModelsAndQualifiedTargets() throws {
        let raw = #"{"hosts":[null,7,{"id":"workshop","reachable":true,"capacity":{"used":"bad","slots":6},"units":[null,7,{"name":"planner","target":"planner:0","activity":42,"future":true},{}]}],"future":{}}"#
        let status = try JSONDecoder().decode(StatusData.self, from: Data(raw.utf8))
        try expectEqual(status.hosts?.count, 1)
        let host = try require(status.hosts?.first)
        try expectNil(host.capacity?.used)
        try expectEqual(host.units?.count, 2)
        try expectEqual(host.units?.first?.reference(on: "workshop")?.id, "workshop:planner")
        try expectNil(host.units?.first?.activity)
        try expectNil(host.units?.last?.reference(on: "workshop"))
        let inconsistent = try JSONDecoder().decode(UnitStatus.self, from: Data(#"{"id":"build-box:planner","name":"planner"}"#.utf8))
        try expectNil(inconsistent.reference(on: "workshop"))
        try expectThrows(try UnitReference(host: "all", unit: "planner"))
        try expectThrows(try UnitReference(host: "workshop\r", unit: "planner"))
        try expectThrows(try UnitReference(host: "workshop", unit: "planner\r"))
        try expectThrows(try UnitReference(host: "workshop", unit: "default:%1"))
        try expectThrows(try DecisionReference(host: "workshop", decisionID: "anything"))
    }

    func testPartialStatusRemainsUsable() async throws {
        let transport = RecordingTransport { request in
            reply(request, payload: #"{"hosts":[{"id":"workshop","reachable":true},{"id":"build-box","reachable":false}]}"#, ok: false, error: #"{"kind":"partial","code":"partial","message":"One host unavailable"}"#)
        }
        let result = try await client(transport).status()
        try expectEqual(result.value.hosts?.count, 2)
        try expectEqual(result.partial?.kind, "partial")
        try expectEqual(result.value.hosts?.last?.reachable, false)
    }

    func testServerRefusalRetainsMessageHintAndCodeWithoutSecret() async throws {
        let transport = RecordingTransport { request in
            reply(request, ok: false, error: #"{"kind":"refused","code":"answer_forgery","message":"Rejected test-secret","hint":"Do not include test-secret"}"#)
        }
        do {
            _ = try await client(transport).send(to: UnitReference(host: "workshop", unit: "planner"), text: "hello")
            try fail("Expected refusal")
        } catch let error as MobileError {
            try expectEqual(error.kind, .server)
            try expectEqual(error.code, "answer_forgery")
            try expectEqual(error.message, "Rejected <redacted>")
            try expectEqual(error.hint, "Do not include <redacted>")
        }
    }

    func testEveryRedirectIsRefusedAndWritesAreNeverRetried() async throws {
        for status in [301, 302, 303, 307, 308] {
            let transport = RecordingTransport { request in reply(request, status: status) }
            do { _ = try await client(transport).status(); try fail("Expected redirect refusal") }
            catch let error as MobileError { try expectEqual(error.kind, .redirect) }
            do { _ = try await client(transport).send(to: UnitReference(host: "workshop", unit: "planner"), text: "hello"); try fail("Expected uncertainty") }
            catch let error as MobileError { try expectTrue(error.isUncertain) }
            let count = await transport.requests.count
            try expectEqual(count, 2)
        }
    }

    func testUnknownWriteOutcomeDoesNotRetry() async throws {
        let unit = try UnitReference(host: "workshop", unit: "planner")
        let handlers: [@Sendable (URLRequest) async throws -> HTTPResult] = [
            { _ in throw URLError(.networkConnectionLost) },
            { reply($0, schema: "airship/v2") },
            { reply($0, command: "stop") },
            { reply($0) },
            { reply($0, payload: #"{"result":"unknown"}"#) },
            { reply($0, payload: #"{"result":"sent","unit":"other-box:planner"}"#) },
            { reply($0, ok: false, error: #"{"kind":"not_ready","code":"not_submitted"}"#) },
            { reply($0, ok: false, error: #"{"kind":"future_error","code":"new_code"}"#) },
            { reply($0, ok: false, error: #"{"kind":"refused","code":"mobile_outcome_unknown"}"#) },
            { reply($0, ok: false, error: #"{"kind":"refused","details":{"outcome":"unknown"}}"#) },
            { reply($0, ok: false, status: 502, error: #"{"kind":"refused"}"#) },
            { _ in throw CancellationError() },
            { HTTPResult(data: Data("Bad gateway".utf8), response: HTTPURLResponse(url: $0.url!, statusCode: 502, httpVersion: nil, headerFields: nil)!) },
        ]
        for handler in handlers {
            let transport = RecordingTransport(handler)
            do { _ = try await client(transport).send(to: unit, text: "hello"); try fail("Expected uncertainty") }
            catch let error as MobileError { try expectTrue(error.isUncertain) }
            let count = await transport.requests.count
            try expectEqual(count, 1)
        }
    }

    func testReadRejectsWrongSchemaOriginAndOversizedResponse() async throws {
        let handlers: [@Sendable (URLRequest) async throws -> HTTPResult] = [
            { reply($0, schema: "airship/v2") },
            { reply($0, command: "decisions ls") },
            { reply($0, url: URL(string: "https://other.example/v1/status")!) },
            { HTTPResult(data: Data(repeating: 32, count: MobileClient.responseLimit + 1), response: HTTPURLResponse(url: $0.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!) },
        ]
        for handler in handlers {
            do { _ = try await client(RecordingTransport(handler)).status(); try fail("Expected invalid response") }
            catch let error as MobileError { try expectEqual(error.kind, .invalidResponse) }
        }
        let transport = RecordingTransport { _ in throw MobileError(.invalidResponse, "Server response is too large.") }
        do { _ = try await client(transport).status(); try fail("Expected transport rejection") }
        catch let error as MobileError { try expectEqual(error.kind, .invalidResponse) }
    }

    func testValidationDoesNotIssueARequest() async throws {
        let transport = RecordingTransport()
        for text in [" \n", "Contains\0null", String(repeating: "a", count: 16_385), String(repeating: "é", count: 8193), String(repeating: "\u{01}", count: 6000)] {
            do { _ = try await client(transport).send(to: UnitReference(host: "workshop", unit: "planner"), text: text); try fail("Expected validation failure") }
            catch let error as MobileError { try expectEqual(error.kind, .invalidInput) }
            do { _ = try await client(transport).answer(DecisionReference(host: "workshop", decisionID: "d-123456abcdef"), text: text); try fail("Expected validation failure") }
            catch let error as MobileError { try expectEqual(error.kind, .invalidInput) }
        }
        let count = await transport.requests.count
        try expectEqual(count, 0)
    }

    func testBridgeTextLimitAcceptsExactUTF8Boundary() async throws {
        let transport = RecordingTransport()
        let client = try client(transport)
        let text = String(repeating: "é", count: 8192)
        _ = try await client.send(to: UnitReference(host: "workshop", unit: "planner"), text: text)
        _ = try await client.answer(DecisionReference(host: "workshop", decisionID: "d-123456abcdef"), text: text)
        let requests = await transport.requests
        try expectEqual(requests.count, 2)
        for request in requests {
            let body = try require(request.httpBody)
            try expectTrue(body.count <= 32 * 1024)
            try expectEqual(try JSONDecoder().decode([String: String].self, from: body)["text"], text)
        }
    }

    func testAnswerRequiresMatchingAnsweredDecisionAndKnownDelivery() async throws {
        let target = try DecisionReference(host: "workshop", decisionID: "d-123456abcdef")
        for payload in [
            "{}",
            #"{"delivery":"queued"}"#,
            #"{"delivery":"queued","decision":{"host":"build-box","id":"d-123456abcdef","status":"answered"}}"#,
            #"{"delivery":"queued","decision":{"host":"workshop","id":"d-abcdef123456","status":"answered"}}"#,
            #"{"delivery":"queued","decision":{"host":"workshop","id":"d-123456abcdef","status":"open"}}"#,
            #"{"delivery":"unconfirmed","decision":{"host":"workshop","id":"d-123456abcdef","status":"delivery_unknown","delivery_pending":true}}"#,
            #"{"delivery":"future","decision":{"host":"workshop","id":"d-123456abcdef","status":"answered"}}"#,
        ] {
            let transport = RecordingTransport { reply($0, payload: payload) }
            do { _ = try await client(transport).answer(target, text: "Answer"); try fail("Expected unconfirmed answer") }
            catch let error as MobileError { try expectTrue(error.isUncertain) }
            try expectEqual(await transport.requests.count, 1)
        }
        for delivery in ["sent", "queued", "poll"] {
            let transport = RecordingTransport { request in
                reply(request, payload: #"{"delivery":""# + delivery + #"","decision":{"host":"workshop","id":"d-123456abcdef","status":"answered","answer":"Answer"}}"#)
            }
            let receipt = try await client(transport).answer(target, text: "Answer \n")
            try expectEqual(receipt.decision?.answer, "Answer")
        }
    }

    func testPeekAcceptsNameAndInternalIDForNameOnlyStatusRow() async throws {
        let status = #"{"hosts":[{"id":"workshop","units":[{"id":"workshop:planner","name":"planner"}]}]}"#
        let internalID = "u-0123456789abcdef0123456789abcdef"
        for unit in ["planner", "workshop:planner", internalID] {
            let transport = RecordingTransport { request in
                if request.url?.lastPathComponent == "status" { return reply(request, payload: status) }
                return reply(request, payload: #"{"host":"workshop","unit":"\#(unit)","target":"planner:0","lines":["Hello"]}"#)
            }
            let client = try client(transport)
            let snapshot = try await client.status().value
            let target = try require(SessionDirectory(snapshot.hosts ?? []).sections.first?.sessions.first?.id)
            try expectNil(target.unitID)
            let output = try await client.peek(target)
            try expectEqual(output.value.lines, ["Hello"])
            try expectEqual(await transport.requests.last?.url?.query, "target=workshop%3Aplanner")
        }
        let target = try UnitReference(host: "workshop", unit: "planner")
        let stableTarget = try UnitReference(host: "workshop", unit: "planner", unitID: "u-fedcba9876543210fedcba9876543210")
        for (target, payload) in [
            (target, #"{"host":"build-box","unit":"planner"}"#),
            (target, #"{"host":"build-box","unit":"\#(internalID)"}"#),
            (target, #"{"unit":"\#(internalID)"}"#),
            (target, #"{"host":"workshop","unit":"u-other"}"#),
            (stableTarget, #"{"host":"workshop","unit":"\#(internalID)"}"#),
        ] {
            let transport = RecordingTransport { reply($0, payload: payload) }
            do {
                _ = try await client(transport).peek(target)
                try fail("Expected a session mismatch")
            } catch let error as MobileError { try expectEqual(error.kind, .invalidResponse) }
        }
    }

    func testNativeSendReceiptAcceptsScopedUnitName() async throws {
        let target = try UnitReference(host: "workshop", unit: "planner")
        let transport = RecordingTransport { reply($0, payload: #"{"unit":"planner","host":"workshop","result":"queued"}"#) }
        let receipt = try await client(transport).send(to: target, text: "Keep the exact text  ")
        try expectEqual(receipt.unit, "planner")
        try expectEqual(receipt.result, "queued")
        let wrongHost = RecordingTransport { reply($0, payload: #"{"unit":"planner","host":"build-box","result":"sent"}"#) }
        do { _ = try await client(wrongHost).send(to: target, text: "hello"); try fail("Wrong host receipt") }
        catch let error as MobileError { try expectTrue(error.isUncertain) }
    }

    func testNativeOperationUncertaintyRetainsInspectionWithoutRetry() async throws {
        let transport = RecordingTransport { request in
            reply(request, ok: false, status: 503, error: #"{"kind":"unreachable","code":"operation_outcome_unknown","message":"Delivery could not be confirmed","details":{"operation_id":"op-synthetic","inspect":"airship operation show op-synthetic"}}"#)
        }
        do {
            _ = try await client(transport).send(to: UnitReference(host: "workshop", unit: "planner"), text: "Keep spacing  ")
            try fail("Expected uncertainty")
        } catch let error as MobileError {
            try expectTrue(error.isUncertain)
            try expectEqual(error.code, "operation_outcome_unknown")
            try expectEqual(error.hint, "airship operation show op-synthetic")
        }
        let count = await transport.requests.count
        try expectEqual(count, 1)
    }

    func testNativeFailedHostMergesReturnedFieldsBeforeCache() throws {
        let decoder = JSONDecoder()
        let cached = try decoder.decode(HostStatus.self, from: Data(#"{"id":"workshop","label":"Workshop","reachable":true,"units":[{"name":"planner"}],"capacity":{"slots":4}}"#.utf8))
        let failed = try decoder.decode(HostStatus.self, from: Data(#"{"id":"workshop","reachable":true,"capacity":{"slots":8},"error":{"kind":"refused","code":"version_skew"}}"#.utf8))
        let merged = failed.retaining(cached)
        try expectEqual(merged.units?.first?.name, "planner")
        try expectEqual(merged.capacity?.slots, 8)
        try expectTrue(merged.isReachable)
        try expectFalse(merged.acceptsWrites)
        let successful = try decoder.decode(HostStatus.self, from: Data(#"{"id":"workshop","reachable":true,"units":[]}"#.utf8)).retaining(cached)
        try expectEqual(successful.units?.count, 0)
        try expectTrue(successful.acceptsWrites)
    }

    func testSessionDisablesPersistenceAndDelegateNeverFollowsRedirects() throws {
        let configuration = HTTPSession.configuration()
        try expectNil(configuration.urlCache)
        try expectNil(configuration.httpCookieStorage)
        try expectNil(configuration.urlCredentialStorage)
        try expectFalse(configuration.httpShouldSetCookies)
        try expectFalse(configuration.waitsForConnectivity)
        try expectTrue(configuration.timeoutIntervalForRequest > 45)
        try expectTrue(configuration.timeoutIntervalForResource > configuration.timeoutIntervalForRequest)
        let session = URLSession(configuration: configuration)
        defer { session.invalidateAndCancel() }
        let request = URLRequest(url: URL(string: "https://controller.example/v1/status")!)
        let task = session.dataTask(with: request)
        let followed = LockedBox(true)
        RedirectBlocker().urlSession(session, task: task, willPerformHTTPRedirection: HTTPURLResponse(url: request.url!, statusCode: 307, httpVersion: nil, headerFields: nil)!, newRequest: request) {
            followed.set($0 != nil)
        }
        try expectFalse(followed.get())
    }

    func testDemoExercisesReadsWritesAndOfflineWithoutServices() async throws {
        let transport = DemoTransport()
        let client = MobileClient(connection: try Connection(serverURL: "https://demo.invalid", token: "demo-only"), transport: transport)
        let status = try await client.status()
        try expectEqual(status.value.hosts?.count, 2)
        let target = try UnitReference(host: "workshop", unit: "planner")
        let text = " Keep this\nverbatim. "
        let sent = try await client.send(to: target, text: text)
        try expectEqual(sent.result, "queued")
        let output = try await client.peek(target)
        try expectTrue(output.value.lines?.contains("> " + text) == true)
        let decisions = try await client.decisions().value.decisions ?? []
        let decision = try require(decisions.first?.reference)
        let recommendation = try require(decisions.first?.recommendation)
        let receipt = try await client.answer(decision, text: recommendation)
        try expectEqual(receipt.decision?.answer, recommendation)
        let remaining = try await client.decisions().value.decisions
        try expectEqual(remaining?.count, 2)
        try expectEqual(remaining?.last?.action?.title, "Add machine")
        await transport.setOffline(true)
        do { _ = try await client.status(); try fail("Expected offline") }
        catch let error as MobileError { try expectEqual(error.kind, .offline) }
    }
}
