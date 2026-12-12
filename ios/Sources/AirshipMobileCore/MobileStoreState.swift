public enum ConnectionPhase: Equatable, Sendable {
    case disconnected, connecting, online, offline, paused
    public var label: String {
        switch self {
        case .disconnected: return "Disconnected"
        case .connecting: return "Connecting"
        case .online: return "Connected"
        case .offline: return "Offline"
        case .paused: return "Paused"
        }
    }
}

public enum WriteKey: Hashable, Sendable {
    case interrupt(UnitReference)
    case resume(host: String, session: String)
    case send(ConversationReference), answer(DecisionReference), queue(UnitReference), settings(UnitReference), dialog(UnitReference)

    func unconfirmed(_ issue: MobileError = .uncertain) -> WriteState {
        if case .interrupt = self {
            return .uncertain(MobileError(.uncertainWrite, "Interrupt unconfirmed",
                hint: "Check the current turn on the computer before interrupting again.", code: issue.code))
        }
        if case .resume = self {
            return .uncertain(MobileError(.uncertainWrite, "Resume unconfirmed",
                hint: "Check Sessions and the operation on the Mac before trying again.", code: issue.code))
        }
        if case .queue = self {
            return .uncertain(MobileError(.uncertainWrite, "Queue change unconfirmed",
                                          hint: "Check the server queue before making another change.", code: issue.code))
        }
        if case .settings = self {
            return .uncertain(MobileError(.uncertainWrite, "Change unconfirmed",
                hint: "Check the launch, account and pending settings on the Mac before trying again.", code: issue.code))
        }
        if case .dialog = self {
            return .uncertain(MobileError(.uncertainWrite, issue.message, hint: "Check Terminal on the Mac before choosing again.", code: issue.code))
        }
        guard case .send(let conversation) = self,
              issue.hint == MobileError.uncertain.hint || issue.hint?.isEmpty != false else { return .uncertain(issue) }
        let hint = "Check Recent output and the queue on your computer for \(conversation.label) before sending again."
        return .uncertain(MobileError(.uncertainWrite, issue.message, hint: hint, code: issue.code))
    }
}

public enum WriteState: Equatable, Sendable {
    case sending, succeeded(String), failed(MobileError), uncertain(MobileError)
    public var error: MobileError? {
        switch self { case .failed(let error), .uncertain(let error): return error; default: return nil }
    }
    public var isUncertain: Bool { if case .uncertain = self { return true }; return false }
}

extension MobileStore {
    public func availability(of feature: MobileCapability, on hostID: String? = nil) -> Availability {
        if phase == .connecting { return .loading }
        guard capabilities.contains(feature) else { return .unsupported }
        guard isForeground, phase == .online else { return .stale }
        if let hostID, host(hostID)?.acceptsWrites != true { return .stale }
        return .available
    }

    public func canAnswer(_ target: DecisionReference) -> Bool {
        phase == .online && isForeground && inboxIssue(on: target.host) == nil && host(target.host)?.acceptsWrites == true
            && decision(target)?.acceptsText == true && writeStates[.answer(target)]?.isUncertain != true
    }
    public func maySubmit(_ key: WriteKey) -> Bool { !isWriting && writeStates[key]?.isUncertain != true }
}
