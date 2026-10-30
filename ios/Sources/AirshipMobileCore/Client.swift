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

    // Keychain data goes through the same checks as manual entry.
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
    // The bridge may spend 45 seconds in the CLI before responding.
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
        config.httpMaximumConnectionsPerHost = 2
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
        // Bound accumulation even if a broken proxy sends an endless body.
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

    public func status() async throws -> ReadResult<StatusData> {
        try await request("status", command: "status")
    }
    public func decisions() async throws -> ReadResult<DecisionsData> {
        try await request("decisions", command: "decisions ls")
    }
    public func peek(_ target: UnitReference) async throws -> ReadResult<PeekData> {
        try await request("peek", command: "peek", target: target.id)
    }
    public func send(to target: UnitReference, text: String) async throws -> MutationData {
        try validate(text)
        let result: ReadResult<MutationData> = try await request("send", command: "send", body: ["target": target.id, "text": text])
        guard ["sent", "queued"].contains(result.value.result ?? ""),
              result.value.unit == nil || result.value.unit == target.id || result.value.unit == target.unit,
              result.value.host == nil || result.value.host == target.host else { throw MobileError.uncertain }
        return result.value
    }
    public func answer(_ target: DecisionReference, text: String) async throws -> MutationData {
        try validate(text)
        let result: ReadResult<MutationData> = try await request("answer", command: "answer", body: ["host": target.host, "id": target.decisionID, "text": text])
        guard ["sent", "queued", "poll"].contains(result.value.delivery ?? ""),
              result.value.decision?.reference == target,
              result.value.decision?.status == "answered" else { throw MobileError.uncertain }
        return result.value
    }

    private func validate(_ text: String) throws {
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw MobileError(.invalidInput, "Enter a message.")
        }
        guard !text.contains("\0") else { throw MobileError(.invalidInput, "Messages cannot contain a null character.") }
        guard text.utf8.count <= 16 * 1024 else { throw MobileError(.invalidInput, "Message is too long.", hint: "Shorten it to 16 KiB of UTF-8 text or less.") }
    }

    private func request<Payload: Codable & Sendable>(
        _ route: String, command: String, target: String? = nil, body: [String: String]? = nil
    ) async throws -> ReadResult<Payload> {
        let isWrite = body != nil
        guard var parts = URLComponents(url: connection.origin, resolvingAgainstBaseURL: false) else {
            throw MobileError(.invalidInput, "Invalid server origin.")
        }
        parts.path = "/v1/\(route)"
        if let target {
            let allowed = CharacterSet(charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_")
            guard let encoded = target.addingPercentEncoding(withAllowedCharacters: allowed) else {
                throw MobileError(.invalidInput, "Invalid session target.")
            }
            parts.percentEncodedQuery = "target=\(encoded)"
        }
        guard let url = parts.url else { throw MobileError(.invalidInput, "Invalid server address.") }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: HTTPSession.requestTimeout)
        request.httpMethod = isWrite ? "POST" : "GET"
        request.setValue(connection.bearer, forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        request.setValue("no-store", forHTTPHeaderField: "Cache-Control")
        if let body {
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            let encoded = try JSONEncoder().encode(body)
            request.httpBody = encoded
            guard encoded.count <= 32 * 1024 else {
                throw MobileError(.invalidInput, "Message is too long.", hint: "Shorten the message before sending.")
            }
        }

        let result: HTTPResult
        do {
            try Task.checkCancellation()
            result = try await transport.data(for: request)
            try Task.checkCancellation()
        } catch is CancellationError { throw CancellationError() }
        catch let issue as MobileError {
            throw isWrite ? MobileError.uncertain : issue
        }
        catch {
            if isWrite { throw MobileError.uncertain }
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
              envelope.schema == "airship/v1", envelope.command == command, let ok = envelope.ok else {
            if result.response.statusCode == 401 || result.response.statusCode == 403 {
                throw MobileError(.unauthorized, "Connection refused", hint: "Disconnect and check the server address and token.")
            }
            throw isWrite ? MobileError.uncertain : MobileError(.invalidResponse, "The server did not return airship/v1.")
        }
        let isHTTPsuccess = (200...299).contains(result.response.statusCode)
        if ok, isHTTPsuccess, let data = envelope.data {
            return ReadResult(value: data, warnings: envelope.warnings ?? [], partial: nil)
        }
        if !isWrite, !ok, ![401, 403].contains(result.response.statusCode), envelope.error?.kind == "partial", let data = envelope.data {
            return ReadResult(value: data, warnings: envelope.warnings ?? [], partial: envelope.error)
        }
        if !ok, let error = envelope.error {
            let definite = ["usage", "refused", "not_found", "no_capacity", "ambiguous", "not_ready"]
            if isWrite, !definite.contains(error.kind ?? "") || ["not_submitted", "decision_delivery_unknown", "operation_outcome_unknown", "terminal_delivery_unknown"].contains(error.code ?? "") {
                throw MobileError(.uncertainWrite, connection.redacting(error.message) ?? MobileError.uncertain.message,
                                  hint: connection.redacting(error.details?.inspect ?? error.hint) ?? MobileError.uncertain.hint,
                                  code: error.code)
            }
            let kind: MobileError.Kind = [401, 403].contains(result.response.statusCode) ? .unauthorized : .server
            throw MobileError(kind, connection.redacting(error.message) ?? "Request refused",
                              hint: connection.redacting(error.hint), code: error.code)
        }
        throw isWrite ? MobileError.uncertain : MobileError(.invalidResponse, "Invalid server response.")
    }
}
