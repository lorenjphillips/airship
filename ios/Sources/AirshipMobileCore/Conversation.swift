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
    case readOnly(String), paused(String), editable

    var acceptsDraft: Bool {
        if case .readOnly = self { return false }
        return true
    }
}

public enum ComposerAction: Hashable, Sendable {
    case openOrchestrator(UnitReference), restart, inspect, refresh

    public var label: String {
        switch self {
        case .openOrchestrator: "Open orchestrator"
        case .restart: "Restart…"
        case .inspect: "Inspect session"
        case .refresh: "Refresh"
        }
    }
}

extension UnitStatus {
    public var isCommand: Bool { process_kind == "command" }

    private var runsCommand: Bool { isCommand || (role == "lane" && runtime?.isEmpty != false) }
    private var isRunner: Bool {
        process_kind.map { $0 == "runner" } ?? caps?.oneshot ?? (role == "lane")
    }
    private var isFinished: Bool { result != nil || ["done", "failed", "stopped"].contains(activity ?? "") }
    var isMoving: Bool {
        activity == "moving" || (move != nil && !["done", "rolled_back"].contains(move?.state ?? ""))
    }
    var isOpen: Bool { !runsCommand && !isFinished && !isMoving }
    var isRun: Bool { runsCommand || isRunner || role == "lane" }
    var isLocked: Bool { runsCommand || isRunner || (isFinished && !isMoving) }

    func lockedReason(canRestart: Bool) -> String {
        if isRun {
            if isFinished { return "Finished. This run can’t receive messages." }
            return runsCommand ? "Command running. There is no agent to message."
                : "Lane running. It works from its brief and can’t receive messages."
        }
        return canRestart ? "Session stopped. Restart it to send a message."
            : "Session stopped. It can’t be restarted from this phone right now."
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
        if status.isLocked {
            return .readOnly(status.lockedReason(canRestart: sessionActions(for: target).contains(.restart)))
        }
        if capabilities.contains(.conversationSend) && !conversation.supportsGuard {
            return .readOnly("Missing conversation details. Refresh before sending.")
        }
        return status.isMoving ? .paused("This session is moving, so sending waits. If it changes host, open it there and use Recover drafts.") : .editable
    }

    public func composerActions(for conversation: ConversationReference) -> [ComposerAction] {
        guard case .readOnly = liveComposerMode(for: conversation) else { return [] }
        let target = conversation.target
        guard self.conversation(for: target) == conversation, let status = unit(target),
              status.isLocked else { return [.refresh] }
        if status.isRun {
            return (directory.orchestrator(of: target).map { [.openOrchestrator($0)] } ?? []) + [.inspect]
        }
        return (sessionActions(for: target).contains(.restart) ? [.restart] : []) + [.inspect]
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

    private func hasArrivedElsewhere(_ source: ConversationReference) -> Bool {
        guard let unitID = source.target.unitID else { return false }
        return hosts.contains { host in
            guard let id = host.id, id != source.target.host,
                  let status = host.units?.first(where: { $0.unit_id == unitID }),
                  let target = status.reference(on: id), isLive(target),
                  let arrival = conversation(for: target) else { return false }
            return liveComposerMode(for: arrival) == .editable
        }
    }

    private func isDisplaced(_ source: ConversationReference) -> Bool {
        switch liveComposerMode(for: source) {
        case .readOnly: true
        case .paused: hasArrivedElsewhere(source)
        case .editable: !isLive(source.target) && hasArrivedElsewhere(source)
        }
    }

    public var recoverableDrafts: [ConversationReference] {
        drafts.keys.compactMap { key in
            guard case .send(let source) = key, isDisplaced(source) else { return nil }
            return source
        }.sorted { $0.label < $1.label }
    }

    public func canRecover(_ source: ConversationReference, into destination: ConversationReference) -> Bool {
        let sameUnit = source.target.unitID != nil && source.target.unitID == destination.target.unitID
        guard isDisplaced(source), drafts[.send(source)] != nil,
              source.target.host == destination.target.host || sameUnit, composerMode(for: destination) == .editable,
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
        guard isDisplaced(source), drafts[key] != nil else { return false }
        return maySubmit(key)
    }

    public func discard(_ source: ConversationReference) {
        guard canDiscard(source) else { return }
        setDraft("", for: .send(source))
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
