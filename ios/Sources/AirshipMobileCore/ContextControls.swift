import Foundation

public enum ContextAction: Hashable, Sendable {
    case refresh, auto(Bool)

    public var label: String {
        switch self {
        case .refresh: "Request context refresh"
        case .auto(let enabled): "Turn automatic nudges \(enabled ? "on" : "off")"
        }
    }

    var effect: String {
        switch self {
        case .refresh: "The runtime may compact this conversation or write a handoff, clear context and resume. Details can be lost."
        case .auto(true): "Allow automatic nudges, context refreshes and restarts when the host policy calls for them."
        case .auto(false): "Stop future automatic nudges, context refreshes and restarts. Work already requested can continue."
        }
    }
}

extension UnitStatus {
    public var contextActions: [ContextAction] {
        [.refresh] + (auto.map { [.auto(!$0)] } ?? [])
    }

    public func refreshSummary(now: Date = Date()) -> String {
        let nudges = auto.map { $0 ? "on" : "off" } ?? "unknown"
        let phase = refresh.map { $0.phase.isEmpty ? "idle" : $0.phase.replacingOccurrences(of: "_", with: " ") } ?? "unknown"
        let cooldown = coolingUntil(now).map { "until \($0.formatted())" } ?? (refresh == nil ? "unknown" : "none")
        return "Automatic nudges \(nudges) · Refresh \(phase)\nCooldown \(cooldown)"
    }

    func coolingUntil(_ now: Date) -> Date? {
        guard let deadline = refresh?.cooldown_until, Double(deadline) > now.timeIntervalSince1970 else { return nil }
        return Date(timeIntervalSince1970: Double(deadline))
    }
}

public struct ContextReview: Equatable, Sendable {
    let id = UUID()
    let owner: UUID
    let source: ConversationReference
    let original: UnitStatus
    let expires = ContinuousClock.now + .seconds(300)
    public let action: ContextAction
    public var summary: String { "\(source.label)\n\(original.settingsSummary)\n\(original.refreshSummary())\n\(action.effect)" }
}

struct ContextReceipt: Codable, Sendable {
    let unit, mode, phase: String?
    let auto: Bool?
    let delivery: MutationData?

    func message(_ review: ContextReview) throws -> String {
        let target = review.source.target
        guard unit == "\(target.host):\(target.unit)" else { throw MobileError.uncertain }
        switch review.action {
        case .auto(let enabled):
            guard auto == enabled else { throw MobileError.uncertain }
            return "Automatic nudges turned \(enabled ? "on" : "off")"
        case .refresh:
            guard (mode == "compact" && phase == "requested") || (mode == "handoff" && phase == "handoff"),
                  let delivery, target.matchesResponse(unit: delivery.unit, host: delivery.host, allowName: true),
                  ["sent", "queued"].contains(delivery.result ?? "") else { throw MobileError.uncertain }
            return delivery.result == "queued" ? "Refresh request queued" : "Refresh requested"
        }
    }
}

extension MobileStore {
    public func contextRestriction(_ action: ContextAction, for source: ConversationReference,
                                   owner: UUID, now: Date = Date()) -> String? {
        let target = source.target
        guard isSelected(source, owner: owner), let unit = unit(target), unit.displayName == target.unit,
              isLive(target), (host(target.host)?.stale_s ?? 0) <= 0 else { return "Refresh the session status first." }
        let supported = action == .refresh ? unit.caps?.refresh : (unit.caps?.auto ?? unit.caps?.refresh)
        guard source.supportsGuard, unit.process_kind == "session", supported == true else {
            return unit.caps_reason ?? "This session does not support context changes."
        }
        guard capabilities.contains(action == .refresh ? .refresh : .auto) else { return "Disabled on the controller." }
        guard unit.permissions?.read_only != true, host(target.host)?.permissions?.read_only != true else { return "Read-only session." }
        if unit.move != nil && !["done", "rolled_back"].contains(unit.move?.state ?? "") || unit.activity == "moving" {
            return "Wait for the move to finish."
        }
        if let reason = unit.readOnlyReason { return reason }
        guard composerMode(for: source) == .editable else { return "Take over this session first." }
        guard let refresh = unit.refresh else { return "Refresh state unavailable." }
        guard refresh.phase.isEmpty else { return "A refresh is already in progress." }
        guard unit.phase == "live", unit.activity == "idle", unit.blocked == nil, unit.pending == nil else {
            return "Wait for an idle session with no pending changes."
        }
        guard !mutationRefreshPending, maySubmit(.context(target)), maySubmit(.session(target)),
              maySubmit(.settings(target)) else { return "Check the outstanding change first." }
        switch action {
        case .refresh:
            if unit.coolingUntil(now) != nil { return "Wait for the refresh cooldown to end." }
            if unit.queue?.messages.contains(where: { $0.status != "delivered" }) == true {
                return "Check outstanding input in the server queue first."
            }
        case .auto(let enabled):
            guard unit.auto == !enabled else { return "Nudge state is unknown or already matches." }
        }
        return nil
    }

    public func reviewContext(_ action: ContextAction, for source: ConversationReference, owner: UUID) -> ContextReview? {
        guard contextRestriction(action, for: source, owner: owner) == nil, let unit = unit(source.target) else { return nil }
        let review = ContextReview(owner: owner, source: source, original: unit, action: action)
        contextReview = review
        return review
    }

    public func canConfirm(_ review: ContextReview) -> Bool {
        guard contextReview == review, ContinuousClock.now < review.expires,
              let current = unit(review.source.target), current.session_id == review.original.session_id,
              current.auto == review.original.auto, current.refresh == review.original.refresh,
              current.runtime == review.original.runtime, current.account == review.original.account,
              current.currentModel == review.original.currentModel, current.effort == review.original.effort,
              current.ctx_tokens == review.original.ctx_tokens, current.ctx_window == review.original.ctx_window,
              current.ctx_limit == review.original.ctx_limit else { return false }
        return contextRestriction(review.action, for: review.source, owner: review.owner) == nil
    }

    public func cancelContext(_ review: ContextReview) {
        if contextReview == review { contextReview = nil }
    }

    @discardableResult
    public func confirmContext(_ review: ContextReview) async -> Bool {
        guard !Task.isCancelled, canConfirm(review) else { return false }
        contextReview = nil
        let target = review.source.target, ticket = generation
        let success = await write(.context(target)) { client in
            let result = try await client.request(.context(review))
            guard conversation(for: target) == review.source, unit(target)?.session_id == review.original.session_id else {
                throw MobileError.uncertain
            }
            return try result.value.message(review)
        }
        guard generation == ticket else { return false }
        mutationRefreshPending = true
        await refresh()
        return success
    }
}
