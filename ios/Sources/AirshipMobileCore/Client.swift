import Foundation

public struct MobileError: Error, LocalizedError, Equatable, Sendable {
    public enum Kind: Sendable { case invalidInput, offline, unauthorized, redirect, invalidResponse, server, uncertainWrite, credentials }
    public let kind: Kind
    public let message: String
    public let hint: String?
    public let code: String?
    public var errorDescription: String? { message }
    public var isUncertain: Bool { kind == .uncertainWrite }

    public init(_ kind: Kind, _ message: String, hint: String? = nil, code: String? = nil) {
        self.kind = kind
        self.message = message
        self.hint = hint
        self.code = code
    }
    public static let uncertain = MobileError(
        .uncertainWrite, "Delivery unconfirmed",
        hint: "Check the session output or decision status before sending again."
    )
}

public struct Connection: Codable, Equatable, Sendable, CustomDebugStringConvertible {
    public let origin: URL
    private let token: String
    public var debugDescription: String { "Connection(HTTPS, token: <redacted>)" }
    var bearer: String { "Bearer \(token)" }

    public init(serverURL: String, token: String) throws {
        let input = serverURL.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !input.contains("\\"), !input.contains(where: { $0.isWhitespace || $0.isNewline }),
              var parts = URLComponents(string: input), parts.scheme?.lowercased() == "https",
              let host = parts.host, !host.isEmpty, !host.contains("%"),
              parts.user == nil, parts.password == nil, parts.query == nil, parts.fragment == nil,
              parts.path.isEmpty || parts.path == "/",
              parts.port.map({ (1...65535).contains($0) }) ?? true else {
            throw MobileError(.invalidInput, "Use an HTTPS server address.", hint: "Enter the origin only, without a path, login, query or fragment.")
        }
        guard !token.isEmpty, token.utf8.count <= 4096,
              token.utf8.allSatisfy({ (33...126).contains($0) }) else {
            throw MobileError(.invalidInput, "Enter a valid bearer token.", hint: "Tokens cannot contain spaces or line breaks.")
        }
        parts.scheme = "https"
        parts.path = ""
        guard let origin = parts.url else { throw MobileError(.invalidInput, "Use an HTTPS server address.") }
        self.origin = origin
        self.token = token
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        try self.init(serverURL: container.decode(URL.self, forKey: .origin).absoluteString,
                      token: container.decode(String.self, forKey: .token))
    }

    func redacting(_ value: String?) -> String? {
        value?.replacingOccurrences(of: token, with: "<redacted>")
    }
}

public struct HTTPResult: Sendable {
    public let data: Data
    public let response: HTTPURLResponse
    public init(data: Data, response: HTTPURLResponse) { self.data = data; self.response = response }
}

public protocol HTTPTransport: Sendable {
    func data(for request: URLRequest) async throws -> HTTPResult
    func cancel()
}

final class RedirectBlocker: NSObject, URLSessionTaskDelegate, Sendable {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping @Sendable (URLRequest?) -> Void) {
        completionHandler(nil)
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didReceive challenge: URLAuthenticationChallenge,
                    completionHandler: @escaping @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        if challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust {
            completionHandler(.performDefaultHandling, nil)
        } else {
            completionHandler(.cancelAuthenticationChallenge, nil)
        }
    }
}

public final class HTTPSession: HTTPTransport, Sendable {
    private let session: URLSession
    static let requestTimeout: TimeInterval = 55

    public init() {
        session = URLSession(configuration: Self.configuration(), delegate: RedirectBlocker(), delegateQueue: nil)
    }

    static func configuration() -> URLSessionConfiguration {
        let config = URLSessionConfiguration.ephemeral
        config.urlCache = nil
        config.httpCookieStorage = nil
        config.urlCredentialStorage = nil
        config.httpShouldSetCookies = false
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        config.timeoutIntervalForRequest = requestTimeout
        config.timeoutIntervalForResource = 65
        config.waitsForConnectivity = false
        config.httpMaximumConnectionsPerHost = 4
        return config
    }

    public func data(for request: URLRequest) async throws -> HTTPResult {
        let (bytes, response) = try await session.bytes(for: request)
        defer { bytes.task.cancel() }
        guard let response = response as? HTTPURLResponse else { throw MobileError(.invalidResponse, "Invalid server response.") }
        guard response.expectedContentLength <= MobileClient.responseLimit else {
            throw MobileError(.invalidResponse, "Server response is too large.")
        }
        var data = Data()
        for try await byte in bytes {
            if data.count >= MobileClient.responseLimit { throw MobileError(.invalidResponse, "Server response is too large.") }
            data.append(byte)
        }
        return HTTPResult(data: data, response: response)
    }

    public func cancel() { session.invalidateAndCancel() }
}

public struct ReadResult<Payload: Sendable>: Sendable {
    public let value: Payload
    public let warnings: [WireWarning]
    public let partial: WireError?
    public let capabilities: Set<MobileCapability>
}

public struct MobileClient: Sendable {
    static let responseLimit = 4 * 1024 * 1024
    private let connection: Connection
    private let transport: any HTTPTransport

    public init(connection: Connection, transport: any HTTPTransport = HTTPSession()) {
        self.connection = connection
        self.transport = transport
    }

    public func cancel() { transport.cancel() }
    func redacted(_ value: String) -> String { connection.redacting(value) ?? "" }

    public func status() async throws -> ReadResult<StatusData> {
        let result = try await request(.status)
        guard var hosts = result.value.hosts else { throw MobileError(.invalidResponse, "Missing host list.") }
        for index in hosts.indices {
            hosts[index].error = hosts[index].error.map(connection.sanitized)
        }
        var status = result.value
        status.hosts = hosts
        return ReadResult(value: status, warnings: result.warnings, partial: result.partial, capabilities: result.capabilities)
    }
    public func decisions() async throws -> ReadResult<DecisionsData> {
        let result = try await request(.decisions)
        guard var decisions = result.value.decisions else { throw MobileError(.invalidResponse, "Missing decision list.") }
        for index in decisions.indices {
            decisions[index].delivery_hint = connection.redacting(decisions[index].delivery_hint)
            if let error = decisions[index].action?.error {
                decisions[index].action?.error = connection.sanitized(error)
            }
        }
        return ReadResult(value: DecisionsData(decisions: decisions), warnings: result.warnings,
                          partial: result.partial, capabilities: result.capabilities)
    }
    public func peek(_ target: UnitReference) async throws -> ReadResult<PeekData> {
        let result = try await request(.peek(target))
        guard result.value.lines != nil else { throw MobileError(.invalidResponse, "Missing session output.") }
        guard target.matchesPeekResponse(unit: result.value.unit, host: result.value.host) else {
            throw MobileError(.invalidResponse, "Output belongs to a different session.")
        }
        return result
    }
    func transcript(_ binding: TranscriptBinding, _ read: TranscriptRead, session: String?) async throws -> ReadResult<TranscriptPage> {
        let result = try await request(.transcript(binding.target, read, session: session))
        try binding.validate(result.value, read: read, session: session)
        return result
    }

    public func send(to target: UnitReference, text: String, binding: ConversationReference? = nil) async throws -> MutationData {
        let result = try await request(.send(target, text: text, binding: binding))
        guard ["sent", "queued"].contains(result.value.result ?? ""),
              target.matchesResponse(unit: result.value.unit, host: result.value.host, allowName: true) else { throw MobileError.uncertain }
        return result.value
    }
    public func answer(_ target: DecisionReference, text: String) async throws -> MutationData {
        let result = try await request(.answer(target, text: text))
        guard ["sent", "queued", "poll"].contains(result.value.delivery ?? ""),
              result.value.decision?.reference == target,
              result.value.decision?.status == "answered" else { throw MobileError.uncertain }
        return result.value
    }

    func request<Payload>(_ route: CompanionRequest<Payload>) async throws -> ReadResult<Payload> {
        let request = try route.encoded(for: connection)
        let isWrite = route.isWrite
        try Task.checkCancellation()
        let result: HTTPResult
        do {
            result = try await transport.data(for: request)
            try Task.checkCancellation()
        } catch {
            if isWrite { throw MobileError.uncertain }
            if Task.isCancelled || error is CancellationError { throw CancellationError() }
            if let issue = error as? MobileError {
                throw MobileError(issue.kind, connection.redacting(issue.message) ?? "Request failed",
                                  hint: connection.redacting(issue.hint), code: connection.redacting(issue.code))
            }
            throw MobileError(.offline, "Server unavailable", hint: "Check your connection and the server, then refresh.")
        }
        guard result.data.count <= Self.responseLimit,
              result.response.url == request.url else {
            throw isWrite ? MobileError.uncertain : MobileError(.invalidResponse, "Invalid server response.")
        }
        if (300...399).contains(result.response.statusCode) {
            throw isWrite ? MobileError.uncertain : MobileError(.redirect, "Server redirected the request.", hint: "Use the final HTTPS server address. Redirects are refused.")
        }
        guard let envelope = try? JSONDecoder().decode(Envelope<Payload>.self, from: result.data),
              envelope.schema == "airship/v1", envelope.command == route.command, let ok = envelope.ok else {
            if result.response.statusCode == 401 || result.response.statusCode == 403 {
                throw MobileError(.unauthorized, "Connection refused", hint: "Disconnect and check the server address and token.")
            }
            throw isWrite ? MobileError.uncertain : MobileError(.invalidResponse, "The server did not return airship/v1.")
        }
        let partial = !isWrite && !ok && envelope.error?.kind == "partial"
        if result.response.statusCode == 200, (ok && envelope.error == nil) || partial, let data = envelope.data {
            if let host = route.expectedHost, host != envelope.host {
                if isWrite { throw MobileError.uncertain }
                throw MobileError(.invalidResponse, "Response belongs to another host.")
            }
            let groups = route.isStatus ? envelope.mobile_capabilities ?? [] : []
            return ReadResult(value: data, warnings: (envelope.warnings ?? []).map(connection.sanitized),
                              partial: envelope.error.map(connection.sanitized), capabilities: Set(groups))
        }
        if !ok, let error = envelope.error {
            let definite = ["usage", "refused", "not_found", "no_capacity", "ambiguous", "not_ready"]
            let uncertain = ["not_submitted", "decision_delivery_unknown", "operation_outcome_unknown",
                             "mobile_outcome_unknown", "terminal_delivery_unknown", "dialog_unconfirmed", "interrupt_timeout"]
            if isWrite, (route.inspectAdmittedFailure && error.details?.operation_id != nil) ||
                !definite.contains(error.kind ?? "") || uncertain.contains(error.code ?? "") ||
                error.details?.outcome == "unknown" || result.response.statusCode >= 500 {
                throw MobileError(.uncertainWrite, connection.redacting(error.message) ?? MobileError.uncertain.message,
                                  hint: connection.redacting(error.details?.inspect ?? error.hint) ?? MobileError.uncertain.hint,
                                  code: connection.redacting(error.code))
            }
            let kind: MobileError.Kind = [401, 403].contains(result.response.statusCode) ? .unauthorized : .server
            throw MobileError(kind, connection.redacting(error.message) ?? "Request refused",
                              hint: connection.redacting(error.hint), code: connection.redacting(error.code))
        }
        throw isWrite ? MobileError.uncertain : MobileError(.invalidResponse, "Invalid server response.")
    }
}

private extension Connection {
    func sanitized(_ warning: WireWarning) -> WireWarning {
        WireWarning(code: redacting(warning.code), message: redacting(warning.message), hint: redacting(warning.hint))
    }

    func sanitized(_ error: WireError) -> WireError {
        let details = error.details.map { value in
            WireErrorDetails(hosts: value.hosts?.mapValues(sanitized), operation_id: redacting(value.operation_id),
                             inspect: redacting(value.inspect), outcome: redacting(value.outcome))
        }
        return WireError(kind: redacting(error.kind), code: redacting(error.code), message: redacting(error.message),
                         hint: redacting(error.hint), details: details)
    }
}
