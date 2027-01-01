import Foundation

private func joined(_ parts: [String?], with separator: String = " · ") -> String {
    parts.compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: separator)
}

private func elapsed(since: Double?, now: Date) -> String? {
    guard let age = since.map({ now.timeIntervalSince1970 - $0 }), age >= 0, let total = Int(exactly: age.rounded(.down)) else { return nil }
    switch total {
    case 0..<60: return "Just now"
    case 60..<3600: return "\(total / 60)m ago"
    case 3600..<86400: return "\(total / 3600)h ago"
    default: return "\(total / 86400)d ago"
    }
}

public extension DecisionAction {
    var title: String {
        switch kind {
        case "host.add": "Add machine"
        case "settings.change": "Change settings"
        default: "Unsupported proposal"
        }
    }

    var scope: String {
        switch kind {
        case "host.add": "Install Airship on \(host_id ?? "an unknown host") via SSH alias \(ssh ?? "unknown")."
        case "settings.change": "Review every affected host on the controller."
        default: "The impact of this action is unknown."
        }
    }

    var warning: String {
        switch kind {
        case "host.add": "Verify the destination and review the host checks before enrollment."
        case "settings.change":
            if let runs, !runs.isEmpty {
                "Changes what runs on \(runs) and possibly other hosts. Verify the executable and search paths."
            } else {
                "Verify the command and affected settings on the controller."
            }
        default: "Inspect the full request on the controller."
        }
    }

    var checks: [String] {
        guard kind == "host.add" || check != nil else { return [] }
        return ["Host checks · \(check?.verdict ?? "unavailable")"] + (check?.checks ?? []).map {
            joined([$0.level ?? "Unknown", $0.title ?? $0.id ?? "Check", $0.detail, $0.remedy])
        }
    }
}

public extension Blocked {
    var title: String {
        switch kind {
        case "limit": joined(["Account limit", account])
        case "trust": "Folder trust"
        case "login": "Sign-in required"
        case "picker": "Choose a conversation"
        case "setup": "Runtime setup required"
        case "bypass_confirm": "Permission bypass"
        case "input_held": "Queued messages are held"
        case "permission": "Permission request"
        case "question": "Runtime question"
        default: "Session needs attention"
        }
    }

    var guidance: String {
        switch kind {
        case "limit":
            let reset = until.flatMap { time in
                (0..<253402300800).contains(time) ? Date(timeIntervalSince1970: time).formatted() : nil
            }
            return "Wait for the limit to reset\(reset.map { " at " + $0 } ?? "") or switch accounts in session settings if available."
        case "trust": return "Check the folder in Terminal on the Mac. Approve only if you trust its files and scripts."
        case "login": return "Sign in to the runtime on the session host, then restart the session on the Mac."
        case "picker": return "Open Terminal on the Mac and select the conversation to resume."
        case "setup": return "Open Terminal on the Mac and finish the runtime's first-run setup."
        case "bypass_confirm": return "Review which permission checks would be skipped in Terminal on the Mac before continuing."
        case "input_held": return "Open Terminal on the Mac, then submit or clear the text in the input box."
        case "permission": return "Inspect the requested operation in Terminal on the Mac before granting permission."
        case "question": return "Read the question and choose a response in Terminal on the Mac."
        default: return "Inspect the session in Terminal on the Mac."
        }
    }
}

public struct DecisionCard: Identifiable, Sendable {
    public let id: String
    public let reference: DecisionReference?
    public let decision: Decision
    public let session: UnitReference?
    public let attribution: String
    public func attribution(at now: Date) -> String {
        joined([attribution, elapsed(since: decision.created, now: now)])
    }
    public var inspection: String? {
        guard !decision.isOpen else { return nil }
        let move = decision.status == "moving" || decision.moving_to != nil
            ? "Moving to \(decision.moving_to ?? "another host"). Refresh after arrival and inspect the decision there." : nil
        if decision.delivery_pending == true { return "Confirming answer…" }
        if decision.deliveryUnknown {
            return joined([move, "Check Terminal on the Mac before resolving this answer.", decision.delivery_hint], with: "\n")
        }
        return move ?? "Refresh to check the decision status on the controller."
    }

    init(_ decision: Decision, reference: DecisionReference?, index: Int, in directory: SessionDirectory) {
        self.reference = reference
        id = reference?.id ?? "unavailable-\(index)"
        self.decision = decision
        let asker = decision.asker
        let external = asker?.kind == "external"
        let origin = external ? asker?.caller_host : decision.host
        let name = external ? asker?.via_unit : asker?.unit
        if let origin, let name, decision.asker_live != false, external || asker?.kind == "unit" {
            session = directory.session(named: name, on: origin)
        } else {
            session = nil
        }
        let title = session.flatMap { directory.unit($0)?.visibleTitle }
        let who = external
            ? joined([asker?.label ?? "External", name.map { "via \($0)" }, origin.map { "on \($0)" }], with: " ")
            : asker?.displayName
        attribution = joined([title == name ? nil : title, who ?? "Unknown asker", decision.host.map { "Host \($0)" }])
    }
}

public struct Inbox: Sendable {
    public let asks: [DecisionCard]
    public let proposals: [DecisionCard]
    public let blocked: [SessionItem]
    public var isEmpty: Bool { asks.isEmpty && proposals.isEmpty && blocked.isEmpty }
}

public extension MobileStore {
    func age(of blocked: Blocked, at now: Date) -> String? {
        elapsed(since: blocked.since, now: now + clockOffset)
    }

    func card(for target: DecisionReference) -> DecisionCard? {
        decision(target).map { DecisionCard($0, reference: target, index: 0, in: directory) }
    }

    func inbox(matching query: String) -> Inbox {
        let filter = query.trimmingCharacters(in: .whitespacesAndNewlines)
        func matches(_ fields: [String?]) -> Bool {
            filter.isEmpty || fields.contains { $0?.localizedCaseInsensitiveContains(filter) == true }
        }
        let references = decisions.map(\.reference)
        let counts = Dictionary(references.compactMap { $0 }.map { ($0, 1) }, uniquingKeysWith: +)
        let cards = decisions.enumerated().compactMap { index, decision -> DecisionCard? in
            let reference = references[index].flatMap { counts[$0] == 1 ? $0 : nil }
            let card = DecisionCard(decision, reference: reference, index: index, in: directory)
            if filter.isEmpty { return card }
            let action = decision.action
            guard matches([card.attribution, card.session?.unit, decision.id, host(decision.host ?? "")?.label,
                           decision.question, decision.context, decision.recommendation, action?.title, action?.scope,
                           action?.summary, action?.warning] + (decision.options ?? []) + (action?.checks ?? [])) else { return nil }
            return card
        }
        let blocked = directory.blocked.filter { row in
            let unit = row.unit
            return matches([row.id.host, host(row.id.host)?.label, unit.displayName, unit.visibleTitle, unit.runtime,
                            unit.summary, unit.blocked?.title, unit.blocked?.kind, unit.blocked?.text])
        }
        return Inbox(asks: cards.filter { $0.decision.action == nil },
                     proposals: cards.filter { $0.decision.action != nil }, blocked: blocked)
    }
}
