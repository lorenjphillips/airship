import Foundation

public enum SessionAction: String, CaseIterable, Sendable {
    case title, automatic, restart, stop, close

    var capability: MobileCapability {
        switch self {
        case .title, .automatic: .sessionTitle
        case .restart: .sessionRestart
        case .stop: .sessionStop
        case .close: .sessionClose
        }
    }

    public var label: String {
        switch self {
        case .title: "Edit title"
        case .automatic: "Use automatic title"
        case .restart: "Restart"
        case .stop: "Stop"
        case .close: "Close to history"
        }
    }
}

public struct SessionReview: Identifiable, Equatable, Sendable {
    public let id = UUID()
    public let action: SessionAction
    public let source: ConversationReference
    let original: UnitStatus
    public let lanes: Int
    let expires = ContinuousClock.now + .seconds(300)
    public var title: String { original.title ?? "" }
    public var impact: String {
        var interrupt = original.phase == "stopped" ? "" : "This interrupts work and may lose unsaved progress. "
        if stopsLanes { interrupt += "This also stops \(lanes) running \(lanes == 1 ? "lane" : "lanes"). " }
        switch action {
        case .title: return "Change only the conversation title. Use 1–120 characters on one line."
        case .automatic: return "Remove the manual title and let Airship choose one."
        case .restart: return interrupt + "Start a new process for the same saved session. Recover drafts separately."
        case .stop: return interrupt + "End the process and keep the session listed for restart."
        case .close:
            let cleanup = original.owns_worktree == true ? " The host may remove its managed worktree." : ""
            return interrupt + "Remove this session from the list and archive it in history. Resume may be unavailable." + cleanup
        }
    }

    private var stopsLanes: Bool { lanes > 0 && (action == .stop || action == .close) }

    func fields(_ text: String) -> [String: String]? {
        guard let launch = source.launchID, let revision = source.revision else { return nil }
        var body = ["target": source.target.id, "launch_id": launch, "conversation_revision": String(revision),
                    "expected_session": original.session_id ?? ""]
        switch action {
        case .title:
            let trimmed = text.trimmingCharacters(in: .whitespaces)
            guard !trimmed.isEmpty, trimmed != title, trimmed.unicodeScalars.count <= 120,
                  trimmed.rangeOfCharacter(from: .controlCharacters.union(.newlines)) == nil else { return nil }
            body["text"] = trimmed
        case .automatic: body["clear"] = "yes"
        default:
            body["confirm"] = action.rawValue
            body["expected_phase"] = original.phase
            if stopsLanes { body["with_lanes"] = "yes" }
        }
        return body
    }

    func matches(_ unit: UnitStatus?) -> Bool {
        guard let unit, ContinuousClock.now < expires else { return false }
        return unit.session_id == original.session_id && unit.displayName == original.displayName
            && (action.capability == .sessionTitle || unit.phase == original.phase)
            && unit.title == original.title && unit.title_source == original.title_source
            && unit.owns_worktree == original.owns_worktree && unit.account == original.account && unit.runtime == original.runtime && unit.role == original.role
    }

    func submit(_ client: MobileClient, fields: [String: String]) async throws -> String {
        let target = source.target
        if action.capability == .sessionTitle {
            let receipt = try await client.request(CompanionRequest<TitleReceipt>.session(self, fields: fields)).value.unit
            guard receipt.unit_id == target.unitID, receipt.host == target.host else { throw MobileError.uncertain }
            if action == .automatic {
                guard receipt.title_source != "manual", (receipt.title == nil) == (receipt.title_source == nil)
                    else { throw MobileError.uncertain }
                return "Automatic title restored"
            }
            guard receipt.title_source == "manual", receipt.title == fields["text"] else { throw MobileError.uncertain }
            return "Title updated"
        }
        let receipt = try await client.request(CompanionRequest<SessionReceipt>.session(self, fields: fields)).value
        if action == .close {
            guard let row = receipt.history, row.host == target.host, row.unit_id == target.unitID,
                  row.launch_id == source.launchID, row.session_id == original.session_id,
                  validArchive(row.id) else { throw MobileError.uncertain }
            return "Archived \(target.unit) in history"
        }
        guard target.matchesResponse(unit: receipt.unit, host: nil, allowName: true) else { throw MobileError.uncertain }
        if action == .stop {
            guard validArchive(receipt.history_id) else { throw MobileError.uncertain }
            return "Stopped \(target.unit)"
        }
        guard receipt.resumed == true, receipt.session_id == original.session_id else { throw MobileError.uncertain }
        return "Restarted \(target.unit)"
    }

    private func validArchive(_ id: String?) -> Bool {
        id?.range(of: "^h-[0-9a-f]{12}\\z", options: .regularExpression) != nil
    }
}

private struct TitleReceipt: Codable, Sendable {
    let unit: Unit

    struct Unit: Codable, Sendable {
        let unit_id, host: String
        let title, title_source: String?

        init(from decoder: Decoder) throws {
            let fields = try decoder.container(keyedBy: CodingKeys.self)
            unit_id = try fields.decode(String.self, forKey: .unit_id)
            host = try fields.decode(String.self, forKey: .host)
            title = try fields.decode(String?.self, forKey: .title)
            title_source = try fields.decode(String?.self, forKey: .title_source)
        }
    }
}

private struct SessionReceipt: Codable, Sendable {
    struct Archive: Codable, Sendable { let host, id, unit_id, launch_id, session_id: String }
    let unit, history_id, session_id: String?
    let resumed: Bool?
    let history: Archive?
}

extension MobileStore {
    public func repairedSelection(_ target: UnitReference?) -> UnitReference? {
        guard let target, isLive(target), host(target.host)?.units != nil else { return target }
        return unit(target) == nil ? nil : target
    }

    public func sessionActions(for target: UnitReference) -> [SessionAction] {
        guard let source = conversation(for: target), source.supportsGuard, isLive(target),
              let unit = unit(target), unit.process_kind == "session", unit.result == nil,
              unit.permissions?.read_only != true, host(target.host)?.permissions?.read_only != true,
              unit.move == nil || ["done", "rolled_back"].contains(unit.move?.state ?? ""),
              ["working", "idle", "needs_you", "asked", "stopped"].contains(unit.activity ?? ""),
              !mutationRefreshPending, maySubmit(.settings(target)), maySubmit(.session(target)) else { return [] }
        let session = unit.session_id ?? ""
        guard session.unicodeScalars.count <= 256, session.rangeOfCharacter(from: .controlCharacters) == nil else { return [] }
        return SessionAction.allCases.filter { action in
            guard capabilities.contains(action.capability) else { return false }
            if action == .title { return true }
            if action == .automatic { return unit.title_source == "manual" }
            guard unit.phase == "live" || unit.phase == "stopped",
                  unit.role != "lane", unit.caps?.oneshot != true, unit.pending == nil,
                  !session.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return false }
            if action == .restart {
                return unit.caps?.restart == true && (unit.phase == "live" ||
                    host(target.host)?.units?.filter { $0.session_id == session }.count == 1)
            }
            return action == .close || unit.phase == "live"
        }
    }

    public func reviewSession(_ action: SessionAction, for source: ConversationReference) -> SessionReview? {
        guard conversation(for: source.target) == source, sessionActions(for: source.target).contains(action),
              let current = unit(source.target), current.displayName == source.target.unit else { return nil }
        let review = SessionReview(action: action, source: source, original: current, lanes: runningLanes(of: current))
        sessionReview = review
        return review
    }

    private func runningLanes(of owner: UnitStatus) -> Int {
        let lanes = hosts.flatMap { $0.units ?? [] }.filter { $0.role == "lane" }
        var owners = Set([owner.unit_id].compactMap { $0 }), seen = 0
        func owned() -> [UnitStatus] {
            lanes.filter { lane in lane.parent?.split(separator: ":").last.map { owners.contains(String($0)) } == true }
        }
        while owners.count > seen {
            seen = owners.count
            let nested = owned().compactMap(\.unit_id)
            owners.formUnion(nested)
        }
        return owned().filter { $0.phase != "stopped" }.count
    }

    public func cancelSession(_ review: SessionReview) {
        if sessionReview == review { sessionReview = nil }
    }

    public func canConfirm(_ review: SessionReview, title: String = "") -> Bool {
        sessionReviewIsCurrent(review) && review.fields(title) != nil
    }

    public func sessionReviewIsCurrent(_ review: SessionReview) -> Bool {
        let target = review.source.target
        guard let current = unit(target), runningLanes(of: current) <= review.lanes else { return false }
        return sessionReview == review && review.matches(current) && conversation(for: target) == review.source
            && sessionActions(for: target).contains(review.action)
    }

    public func canUndoStop(_ source: ConversationReference) -> Bool {
        let target = source.target
        guard let stoppedSession, stoppedSession.source == source, conversation(for: target) == source,
              ContinuousClock.now < stoppedSession.expires, let unit = unit(target), unit.phase == "stopped",
              unit.session_id == stoppedSession.original.session_id, unit.account == stoppedSession.original.account,
              unit.runtime == stoppedSession.original.runtime, sessionActions(for: target).contains(.restart) else { return false }
        return true
    }

    func reconcileSessionReview() {
        if let review = sessionReview, !sessionReviewIsCurrent(review) { sessionReview = nil }
        if let stoppedSession, !canUndoStop(stoppedSession.source) { self.stoppedSession = nil }
    }

    @discardableResult
    public func confirmSession(_ review: SessionReview, title: String = "") async -> Bool {
        guard !Task.isCancelled, canConfirm(review, title: title), let fields = review.fields(title) else { return false }
        sessionReview = nil
        stoppedSession = nil
        let target = review.source.target, current = generation
        lastSessionChange = target
        let success = await write(.session(target)) { client in try await review.submit(client, fields: fields) }
        guard current == generation else { return false }
        if success && review.action == .stop { stoppedSession = review }
        mutationRefreshPending = true
        await refresh()
        return success
    }
}
