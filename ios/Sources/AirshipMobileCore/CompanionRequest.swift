import Foundation

struct CompanionRequest<Payload: Codable & Sendable>: Sendable {
    private enum Operation: String, Sendable {
        case roles, tiers, status, decisions, peek, dialog, transcript, send, answer, usage, providers, projects
        case hostStatus = "host-status", laneResult = "lane-result"
        case folders, start
        case search, history, resume = "history/resume"
        case launchOptions = "launch-options"
        case launchAccounts = "accounts"
        case edit = "queue/edit", cancel = "queue/cancel", reorder = "queue/reorder"
        case unitCommands = "unit-commands"
        case lane, set, restart, interrupt, refresh, auto
        case sessionTitle = "session/title", sessionRestart = "session/restart"
        case sessionStop = "session/stop", sessionClose = "session/close"
        case dialogReply = "dialog/reply"
        case conversationSend = "conversation/send"
        case accounts = "usage/accounts"
        case roster = "providers/roster"
    }

    private let operation: Operation
    private let query: [(String, String)]
    private let body: Data?
    var command: String {
        switch operation {
        case .hostStatus: "status"
        case .laneResult: "show"
        case .history: "history ls"
        case .resume: "history resume"
        case .roles: "role ls"
        case .tiers: "tiers ls"
        case .sessionTitle, .sessionRestart, .sessionStop, .sessionClose: String(operation.rawValue.dropFirst(8))
        case .decisions: "decisions ls"
        case .conversationSend: "send"
        case .dialogReply: "dialog"
        case .accounts, .launchAccounts: "accounts ls"
        case .providers: "providers ls"
        case .roster: "launch-options"
        case .edit, .cancel, .reorder: operation.rawValue.replacingOccurrences(of: "/", with: " ")
        default: operation.rawValue
        }
    }
    let expectedHost: String?
    var inspectAdmittedFailure: Bool {
        operation == .resume || operation == .lane || operation == .start || operation == .refresh || operation == .auto
    }
    var isStatus: Bool { operation == .status }
    var isWrite: Bool {
        switch operation {
        case .search, .unitCommands, .folders, .history: false
        case .roles, .tiers, .launchOptions, .projects, .launchAccounts: false
        case .hostStatus, .laneResult: false
        case .status, .decisions, .peek, .dialog, .transcript, .usage, .providers, .accounts, .roster: false
        case .interrupt, .resume, .send, .conversationSend, .answer, .set, .restart, .edit, .cancel, .reorder, .dialogReply: true
        case .start, .lane, .refresh, .auto, .sessionTitle, .sessionRestart, .sessionStop, .sessionClose: true
        }
    }

    private init(_ operation: Operation, query: [(String, String)] = [], body: Data? = nil, host: String? = nil) {
        expectedHost = host ?? query.first { $0.0 == "host" }?.1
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
    static func hostStatus(_ id: String) throws -> Self {
        guard validHost(id) else { throw MobileError(.invalidInput, "Choose one machine.") }
        return Self(.hostStatus, query: [("host", id)])
    }
}

extension CompanionRequest where Payload == LaneRead {
    static func laneResult(_ target: UnitReference) -> Self {
        Self(.laneResult, query: [("target", target.id)], host: target.host)
    }
}

extension CompanionRequest where Payload == DecisionsData {
    static var decisions: Self { Self(.decisions) }
}

extension CompanionRequest where Payload == PeekData {
    static func peek(_ target: UnitReference) -> Self {
        Self(.peek, query: [("target", target.id)])
    }
}

extension CompanionRequest where Payload == CommandPage {
    static func commands(_ target: UnitReference) -> Self {
        Self(.unitCommands, query: [("target", target.id)], host: target.host)
    }
}

extension CompanionRequest where Payload == MutationData {
    static func interrupt(_ review: InterruptReview) throws -> Self {
        let source = review.source
        guard source.supportsGuard, let launch = source.launchID, let revision = source.revision else {
            throw MobileError(.invalidInput, "Refresh the conversation before interrupting.")
        }
        var fields = ["target": source.target.id, "launch_id": launch, "conversation_revision": String(revision)]
        fields["turn_id"] = review.turnID
        return try Self(.interrupt, body: JSONEncoder().encode(fields), host: source.target.host)
    }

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
}

extension CompanionRequest where Payload == QueueSnapshot {
    private struct Edit: MessageBody {
        let target, revision, message_id, text: String
    }

    private struct Order: Encodable {
        let target, revision: String
        let message_ids: [String]
    }

    static func edit(_ target: UnitReference, _ revision: UInt64, _ id: String, _ text: String) throws -> Self {
        try Self(.edit, body: encode(Edit(target: target.id, revision: String(revision), message_id: id, text: text)), host: target.host)
    }

    static func cancel(_ target: UnitReference, _ revision: UInt64, _ id: String) throws -> Self {
        try Self(.cancel, body: JSONEncoder().encode(["target": target.id, "revision": String(revision), "message_id": id]), host: target.host)
    }

    static func reorder(_ target: UnitReference, _ revision: UInt64, _ ids: [String]) throws -> Self {
        try Self(.reorder, body: JSONEncoder().encode(Order(target: target.id, revision: String(revision), message_ids: ids)), host: target.host)
    }
}

extension CompanionRequest {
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

enum TranscriptRead: Equatable, Sendable {
    case tail, before(String), after(String), around(String), full(String)
}

extension CompanionRequest where Payload == TranscriptPage {
    static func transcript(_ target: UnitReference, _ read: TranscriptRead, session: String?) throws -> Self {
        var query = [("target", target.id)]
        func add(_ key: String, _ value: String, limit: Int) throws {
            guard value.utf8.count <= limit, !value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                  value.rangeOfCharacter(from: .controlCharacters) == nil else {
                throw MobileError(.invalidInput, "Invalid transcript selector.")
            }
            query.append((key, value))
        }
        if let session {
            guard ![".", ".."].contains(session), !session.contains("/"), !session.contains("\\") else {
                throw MobileError(.invalidInput, "Invalid transcript session.")
            }
            try add("session", session, limit: 256)
        }
        switch read {
        case .tail: break
        case .before(let token): try add("before", token, limit: 1024)
        case .after(let token): try add("after", token, limit: 1024)
        case .around(let id): try add("around", id, limit: 512)
        case .full(let id):
            try add("full", id, limit: 512)
            return Self(.transcript, query: query)
        }
        query.append(("tail", "40"))
        return Self(.transcript, query: query)
    }
}

extension CompanionRequest where Payload == LaunchRoles {
    static var roles: Self { Self(.roles) }
}

extension CompanionRequest where Payload == LaunchTiers {
    static var tiers: Self { Self(.tiers) }
}

extension CompanionRequest where Payload == LaunchOptions {
    static var launchOptions: Self { Self(.launchOptions) }
}

extension CompanionRequest where Payload == Projects {
    static var projects: Self { Self(.projects) }
}

extension CompanionRequest where Payload == Accounts {
    static func accounts(on host: String) throws -> Self {
        guard validHost(host) else { throw MobileError(.invalidInput, "Choose one machine.") }
        return Self(.launchAccounts, query: [("host", host)])
    }
}

extension CompanionRequest where Payload == SettingsReceipt {
    static func change(_ review: LiveReview) throws -> Self {
        let body = try JSONEncoder().encode(review.fields)
        guard body.count <= 32768 else { throw MobileError(.invalidInput, "Settings are too large.") }
        return Self(review.account == nil ? .set : .restart, body: body, host: review.source.target.host)
    }
}

extension CompanionRequest where Payload == FolderPage {
    static func folders(_ folder: LaunchFolder, prefix: String, limit: Int = FolderPage.limit) throws -> Self {
        guard validHost(folder.host), folder.validPath, (1...100).contains(limit),
              prefix.utf8.count <= 128, !prefix.contains("/"), prefix.rangeOfCharacter(from: .controlCharacters) == nil else {
            throw MobileError(.invalidInput, "Check the host, folder and search prefix.")
        }
        return Self(.folders, query: [("host", folder.host), ("path", folder.path),
                                      ("prefix", prefix), ("limit", String(limit))])
    }
}

extension CompanionRequest where Payload == DialogPage {
    static func dialog(_ target: UnitReference) -> Self {
        Self(.dialog, query: [("target", target.id)], host: target.host)
    }
}

extension CompanionRequest where Payload == DialogReceipt {
    static func reply(_ target: UnitReference, prompt: DialogPrompt, index: Int) throws -> Self {
        let fields = ["target": target.id, "kind": prompt.kind, "fingerprint": prompt.fingerprint, "choose": String(index)]
        return try Self(.dialogReply, body: JSONEncoder().encode(fields), host: target.host)
    }
}

extension CompanionRequest where Payload == HistoryList {
    static func history(on host: String) throws -> Self {
        guard validHost(host) else { throw MobileError(.invalidInput, "Choose one machine.") }
        return Self(.history, query: [("host", host)])
    }
}

extension CompanionRequest where Payload == LaunchReceipt {
    static func start(_ review: StartReview) -> Self {
        Self(.start, body: review.body, host: review.folder.host)
    }

    static func lane(_ review: LaneReview) -> Self {
        Self(.lane, body: review.body, host: review.draft.host)
    }

    static func resume(_ review: ResumeReview) throws -> Self {
        let row = review.row
        let fields = ["host": row.host, "id": row.record.id, "name": review.name]
        return try Self(.resume, body: JSONEncoder().encode(fields), host: row.host)
    }
}

extension CompanionRequest {
    static func session(_ review: SessionReview, fields: [String: String]) throws -> Self {
        let operation: Operation = switch review.action {
        case .title, .automatic: .sessionTitle
        case .restart: .sessionRestart
        case .stop: .sessionStop
        case .close: .sessionClose
        }
        return try Self(operation, body: JSONEncoder().encode(fields), host: review.source.target.host)
    }
}

extension CompanionRequest where Payload == SearchPage {
    static func search(_ query: String, before: String?) throws -> Self {
        guard query.unicodeScalars.count <= 256, !query.utf8.contains(0),
              !query.allSatisfy(\.isWhitespace) else {
            throw MobileError(.invalidInput, "Enter up to 256 Unicode scalars without null characters.")
        }
        var fields = ["query": query]
        if let before {
            guard before.utf8.count <= 24576, !before.allSatisfy(\.isWhitespace),
                  before.utf8.allSatisfy({ (32...126).contains($0) }) else {
                throw MobileError(.invalidInput, "Invalid continuation. Search again.")
            }
            fields["before"] = before
        }
        let body = try JSONEncoder().encode(fields)
        guard body.count <= 32768 else { throw MobileError(.invalidInput, "Search request is too large.") }
        return Self(.search, body: body)
    }
}

extension CompanionRequest where Payload == ContextReceipt {
    static func context(_ review: ContextReview) throws -> Self {
        let source = review.source
        guard source.supportsGuard, let launch = source.launchID, let revision = source.revision else {
            throw MobileError(.invalidInput, "Refresh the session details first.")
        }
        var fields = ["target": source.target.id, "launch_id": launch, "conversation_revision": String(revision)]
        if case .auto(let enabled) = review.action { fields["state"] = enabled ? "on" : "off" }
        return try Self(review.action == .refresh ? .refresh : .auto,
                        body: JSONEncoder().encode(fields), host: source.target.host)
    }
}
