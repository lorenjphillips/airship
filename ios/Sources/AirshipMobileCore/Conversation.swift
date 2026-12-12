import Foundation

public struct ConversationReference: Hashable, Sendable {
    public let target: UnitReference
    public let launchID: String?
    public let revision: UInt64?
    private let legacySession: String?
    private let legacyStart: Double?

    init(_ target: UnitReference, status: UnitStatus) {
        self.target = target
        launchID = status.launch_id
        revision = status.conversation_revision
        legacySession = revision == nil ? status.session_id : nil
        legacyStart = launchID == nil ? status.started : nil
    }

    var hasManagedID: Bool {
        guard let id = target.unitID else { return false }
        return id.hasPrefix("u-") && Self.isHexID(id.dropFirst(2))
    }

    var supportsGuard: Bool {
        guard let launchID, revision != nil else { return false }
        return hasManagedID && Self.isHexID(launchID)
    }

    private static func isHexID(_ value: some StringProtocol) -> Bool {
        value.utf8.count == 32 && value.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }

    public var label: String {
        var parts = ["\(target.host):\(target.unit)"]
        if let unitID = target.unitID { parts.append(String(unitID.prefix(10))) }
        if let launchID { parts.append("Launch \(launchID.prefix(8))") }
        if let revision { parts.append("Revision \(revision)") }
        return parts.joined(separator: " · ")
    }
}

public enum ComposerMode: Equatable, Sendable {
    case readOnly(String), takeoverRequired, editable
}

extension UnitStatus {
    struct Completion: Codable, Equatable, Sendable {}
    struct Move: Codable, Equatable, Sendable { var state: String? }

    var readOnlyReason: String? {
        if process_kind == "command" || (role == "lane" && runtime?.isEmpty != false) {
            return "Command output is read-only."
        }
        if result != nil || ["done", "failed", "stopped"].contains(activity ?? "") {
            return "This session has finished."
        }
        if activity == "moving" || (move != nil && !["done", "rolled_back"].contains(move?.state ?? "")) {
            return "Sending is paused during the move."
        }
        return nil
    }

    var programmatic: Bool {
        role == "lane" || parent?.isEmpty == false || process_kind == "runner"
    }
}

extension MobileStore {
    public func isSelected(_ conversation: ConversationReference, owner: UUID) -> Bool {
        selectedOutputOwner == owner && selectedUnit == conversation.target && self.conversation(for: conversation.target) == conversation
    }

    public func conversation(for target: UnitReference) -> ConversationReference? {
        guard let status = unit(target), let current = status.reference(on: target.host) else { return nil }
        return ConversationReference(current, status: status)
    }

    public func composerMode(for conversation: ConversationReference) -> ComposerMode {
        if let hit = search.context?.hit, conversation.target.host == hit.host,
           unit(conversation.target)?.displayName == hit.unit {
            return .readOnly("Return to the conversation to compose.")
        }
        return liveComposerMode(for: conversation)
    }

    func liveComposerMode(for conversation: ConversationReference) -> ComposerMode {
        let target = conversation.target
        guard self.conversation(for: target) == conversation, let status = unit(target) else {
            return .readOnly("The conversation changed. Refresh before sending.")
        }
        if let reason = status.readOnlyReason { return .readOnly(reason) }
        if capabilities.contains(.conversationSend) && !conversation.supportsGuard {
            return .readOnly("Missing conversation details. Refresh before sending.")
        }
        return status.programmatic && takeover != conversation ? .takeoverRequired : .editable
    }

    func isLive(_ target: UnitReference) -> Bool {
        phase == .online && isForeground && host(target.host)?.acceptsWrites == true
    }

    public func canSend(_ target: UnitReference) -> Bool {
        guard isLive(target), let current = conversation(for: target) else { return false }
        return composerMode(for: current) == .editable
    }

    public func canSubmit(_ conversation: ConversationReference) -> Bool {
        let key = WriteKey.send(conversation)
        return isLive(conversation.target) && composerMode(for: conversation) == .editable
            && maySubmit(key) && !draft(for: key).trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && !requiresTerminal(draft(for: key), for: conversation)
    }

    public var recoverableDrafts: [ConversationReference] {
        drafts.keys.compactMap { key in
            guard case .send(let source) = key, case .readOnly = liveComposerMode(for: source) else { return nil }
            return source
        }.sorted { $0.label < $1.label }
    }

    public func canRecover(_ source: ConversationReference, into destination: ConversationReference) -> Bool {
        guard case .readOnly = liveComposerMode(for: source), drafts[.send(source)] != nil,
              source.target.host == destination.target.host, composerMode(for: destination) == .editable,
              drafts[.send(destination)] == nil else { return false }
        return maySubmit(.send(source)) && maySubmit(.send(destination))
    }

    @discardableResult
    public func recover(_ source: ConversationReference, into destination: ConversationReference) -> Bool {
        guard canRecover(source, into: destination) else { return false }
        setDraft(draft(for: .send(source)), for: .send(destination))
        setDraft("", for: .send(source))
        return true
    }

    public func canDiscard(_ source: ConversationReference) -> Bool {
        let key = WriteKey.send(source)
        guard case .readOnly = liveComposerMode(for: source), drafts[key] != nil else { return false }
        return maySubmit(key)
    }

    public func discard(_ source: ConversationReference) {
        guard canDiscard(source) else { return }
        setDraft("", for: .send(source))
    }

    public func canTakeOver(_ conversation: ConversationReference) -> Bool {
        isLive(conversation.target) && composerMode(for: conversation) == .takeoverRequired
    }

    @discardableResult
    public func send(to conversation: ConversationReference, text: String) async -> Bool {
        guard isLive(conversation.target), composerMode(for: conversation) == .editable,
              !requiresTerminal(text, for: conversation),
              let current = self.conversation(for: conversation.target) else { return false }
        let guarded = capabilities.contains(.conversationSend)
        return await write(.send(current), text: text) { client in
            let receipt = try await client.send(to: current.target, text: text, binding: guarded ? current : nil)
            return receipt.result == "queued" ? "Queued" : "Sent"
        }
    }
}
