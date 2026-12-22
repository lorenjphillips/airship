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
    case lane
    case context(UnitReference)
    case session(UnitReference)
    case start
    case interrupt(UnitReference)
    case resume(host: String, session: String)
    case send(ConversationReference), answer(DecisionReference), queue(UnitReference), settings(UnitReference), dialog(UnitReference)

    func unconfirmed(_ issue: MobileError = .uncertain) -> WriteState {
        if case .lane = self {
            return .uncertain(MobileError(.uncertainWrite, "Lane launch unconfirmed",
                hint: "Check Lanes and the operation on the computer before launching again.", code: issue.code))
        }
        if case .interrupt = self {
            return .uncertain(MobileError(.uncertainWrite, "Interrupt unconfirmed",
                hint: "Check the current turn on the computer before interrupting again.", code: issue.code))
        }
        if self == .start {
            return .uncertain(MobileError(.uncertainWrite, "Start unconfirmed",
                hint: "Check Sessions and the operation on the Mac before reviewing again.", code: issue.code))
        }
        if case .resume = self {
            return .uncertain(MobileError(.uncertainWrite, "Resume unconfirmed",
                hint: "Check Sessions and the operation on the Mac before trying again.", code: issue.code))
        }
        if case .context = self {
            return .uncertain(MobileError(.uncertainWrite, "Context change unconfirmed",
                hint: "Check refresh, the queue and automatic nudges on the Mac before trying again.", code: issue.code))
        }
        if case .session = self {
            return .uncertain(MobileError(.uncertainWrite, "Session change unconfirmed",
                hint: "Check the session and history on the Mac before trying again.", code: issue.code))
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
    typealias Reads = MobileReads
    public var hosts: [HostStatus] { directory.hosts }
    public var needsCount: Int { decisions.count + directory.blocked.count }
    public var loadingOutputs: Set<UnitReference> { reads.loadingOutputs }

    public func cancelOutput(_ target: UnitReference) {
        reads.cancel(host: target.host, kind: .peek, request: .peek(target))
    }

    public func loadOutput(_ target: UnitReference) async {
        if let ticket = requestOutput(target) { await reads.wait(for: ticket) }
    }

    public func draft(for key: WriteKey) -> String { drafts[key] ?? "" }

    public func availability(of feature: MobileCapability, on hostID: String? = nil) -> Availability {
        if phase == .connecting { return .loading }
        guard capabilities.contains(feature) else { return .unsupported }
        guard isForeground, phase == .online else { return .stale }
        if let hostID, host(hostID)?.acceptsWrites != true { return .stale }
        return .available
    }

    public func host(_ id: String) -> HostStatus? { directory.host(id) }
    public func unit(_ target: UnitReference) -> UnitStatus? { directory.unit(target) }
    public func decision(_ target: DecisionReference) -> Decision? {
        let matches = decisions.filter { $0.host == target.host && $0.id == target.decisionID }
        return matches.count == 1 ? matches.first : nil
    }
    public func inboxIssue(on host: String) -> MobileError? { inboxError ?? inboxHostErrors[host] }

    public func canAnswer(_ target: DecisionReference) -> Bool {
        phase == .online && isForeground && inboxIssue(on: target.host) == nil && host(target.host)?.acceptsWrites == true
            && decision(target)?.acceptsText == true && writeStates[.answer(target)]?.isUncertain != true
    }
    func retainWrite(_ key: WriteKey, _ state: WriteState) -> Bool {
        guard state != .sending, !state.isUncertain else { return true }
        switch key {
        case .resume(let id, let session): return retainResume(state, on: id, session: session)
        case .session(let target): return unit(target) != nil || lastSessionChange == target
        case .context(let target), .settings(let target), .interrupt(let target), .queue(let target):
            return unit(target) != nil
        case .send(let source): return drafts[key] != nil || conversation(for: source.target) == source
        case .answer, .dialog, .lane, .start: return true
        }
    }

    public func maySubmit(_ key: WriteKey) -> Bool { !isWriting && writeStates[key]?.isUncertain != true }
}
