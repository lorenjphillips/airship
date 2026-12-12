import Foundation

struct CompanionRequest<Payload: Codable & Sendable>: Sendable {
    private enum Operation: String, Sendable {
        case status, decisions, peek, send, answer, usage, providers
        case conversationSend = "conversation/send"
        case accounts = "usage/accounts"
        case roster = "providers/roster"
    }

    private let operation: Operation
    private let query: [(String, String)]
    private let body: Data?
    var command: String {
        switch operation {
        case .decisions: "decisions ls"
        case .conversationSend: "send"
        case .accounts: "accounts ls"
        case .providers: "providers ls"
        case .roster: "launch-options"
        default: operation.rawValue
        }
    }
    var expectedHost: String? { query.first { $0.0 == "host" }?.1 }
    var isStatus: Bool { operation == .status }
    var isWrite: Bool {
        switch operation {
        case .status, .decisions, .peek, .usage, .providers, .accounts, .roster: false
        case .send, .conversationSend, .answer: true
        }
    }

    private init(_ operation: Operation, query: [(String, String)] = [], body: Data? = nil) {
        self.operation = operation
        self.query = query
        self.body = body
    }

    func encoded(for connection: Connection) throws -> URLRequest {
        guard var parts = URLComponents(url: connection.origin, resolvingAgainstBaseURL: false) else {
            throw MobileError(.invalidInput, "Invalid server origin.")
        }
        parts.path = "/v1/" + operation.rawValue
        if !query.isEmpty {
            let allowed = CharacterSet(charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.~")
            let encoded = try query.map { name, value in
                guard let key = name.addingPercentEncoding(withAllowedCharacters: allowed),
                      let field = value.addingPercentEncoding(withAllowedCharacters: allowed) else {
                    throw MobileError(.invalidInput, "Invalid request parameters.")
                }
                return key + "=" + field
            }.joined(separator: "&")
            parts.percentEncodedQuery = encoded
        }
        let size = parts.percentEncodedPath.utf8.count + (parts.percentEncodedQuery.map { 1 + $0.utf8.count } ?? 0)
        guard size <= 2048, let url = parts.url else { throw MobileError(.invalidInput, "Invalid request target.") }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: HTTPSession.requestTimeout)
        request.httpMethod = body == nil ? "GET" : "POST"
        request.setValue(connection.bearer, forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        request.setValue("no-store", forHTTPHeaderField: "Cache-Control")
        if let body {
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = body
        }
        return request
    }
}

extension CompanionRequest where Payload == StatusData {
    static var status: Self { Self(.status) }
}

extension CompanionRequest where Payload == DecisionsData {
    static var decisions: Self { Self(.decisions) }
}

extension CompanionRequest where Payload == PeekData {
    static func peek(_ target: UnitReference) -> Self {
        Self(.peek, query: [("target", target.id)])
    }
}

extension CompanionRequest where Payload == MutationData {
    private struct SendBody: MessageBody {
        let target: String
        let text: String
        let launch_id: String?
        let conversation_revision: String?
    }

    private struct AnswerBody: MessageBody {
        let host: String
        let id: String
        let text: String
    }

    static func send(_ target: UnitReference, text: String, binding: ConversationReference?) throws -> Self {
        if let binding, binding.target != target || !binding.supportsGuard {
            throw MobileError(.invalidInput, "Refresh the conversation before sending.")
        }
        let body = SendBody(target: target.id, text: text, launch_id: binding?.launchID,
                            conversation_revision: binding?.revision.map(String.init))
        return try Self(binding == nil ? .send : .conversationSend, body: encode(body))
    }

    static func answer(_ target: DecisionReference, text: String) throws -> Self {
        let body = AnswerBody(host: target.host, id: target.decisionID, text: text)
        return try Self(.answer, body: encode(body))
    }

    private static func encode(_ body: some MessageBody) throws -> Data {
        let text = body.text
        guard text.utf8.count <= 16 * 1024 else {
            throw MobileError(.invalidInput, "Message is too long.", hint: "Shorten it to 16 KiB of UTF-8 text or less.")
        }
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw MobileError(.invalidInput, "Enter a message.")
        }
        guard !text.utf8.contains(0) else { throw MobileError(.invalidInput, "Messages cannot contain a null character.") }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        let encoded = try encoder.encode(body)
        guard encoded.count <= 32 * 1024 else {
            throw MobileError(.invalidInput, "Message is too long.", hint: "Shorten the message before sending.")
        }
        return encoded
    }
}

private protocol MessageBody: Encodable {
    var text: String { get }
}

extension CompanionRequest where Payload == ReportData {
    static func report(_ part: ReportPart, host: String) throws -> Self {
        guard validHost(host) else { throw MobileError(.invalidInput, "Invalid host.") }
        let operation: Operation = switch part {
        case .accounts: .accounts
        case .spend: .usage
        case .providers: .providers
        case .roster: .roster
        }
        return Self(operation, query: [("host", host)])
    }
}
