import Foundation

@MainActor extension AirshipStore {
    func sessionScope(_ target: TermTarget, unit: Unit) -> String {
        target.host + "|" + TerminalAttachment.processIdentity(unit)
    }

    func retainSession(_ session: SessionLaunch, target: TermTarget, unit: Unit) {
        ownedSessions[sessionScope(target, unit: unit)] = session
    }

    func selectSession(_ target: TermTarget, unit: Unit?) {
        if let prior = sessions[target.id], let owner = prior.launchedUnit { retainSession(prior, target: target, unit: owner) }
        guard let unit else { sessions.removeValue(forKey: target.id); return }
        if let retained = ownedSessions[sessionScope(target, unit: unit)] { sessions[target.id] = retained }
        else if let prior = sessions[target.id], prior.launchedUnit == nil {
            prior.launchedUnit = unit
            retainSession(prior, target: target, unit: unit)
        } else { sessions.removeValue(forKey: target.id) }
    }

    func ensureSession(_ target: TermTarget) {
        guard let unit = unitForDisplay(target) else { return }
        selectSession(target, unit: unit)
        let session: SessionLaunch
        if let existing = sessions[target.id] { session = existing }
        else {
            session = SessionLaunch(CreateState(kind: unit.roleName, name: unit.displayName, host: target.host, runtime: unit.runtime ?? "", cwd: unit.dir ?? "", model: ModelSelection(model: unit.model ?? "", effort: unit.effort ?? "", context: unit.ctx_limit.map(String.init) ?? "", provider: unit.provider ?? "")))
            session.target = target; session.launchedUnit = unit; session.markSubmitted()
            retainSession(session, target: target, unit: unit)
            sessions[target.id] = session
        }
        guard session.metadata == nil, session.rosterHost != target.host || session.rosterLoadedAt == nil else { return }
        session.metadata = Task {
            let pair = await sessionRoster(target.host)
            guard !Task.isCancelled, active, terminal?.id == target.id, sessions[target.id] === session else { return }
            session.roster = pair.0; session.defaults = pair.1
            session.rosterHost = target.host; session.rosterLoadedAt = Date(); session.metadata = nil
        }
    }

    func sessionForInput(_ input: ConversationInput, target: TermTarget) -> SessionLaunch? {
        let values = Array(ownedSessions.values) + (sessions[target.id].map { [$0] } ?? [])
        return values.first {
            $0.target?.host == target.host && $0.launchedUnit?.unit_id == input.unitID && $0.launchedUnit?.launch_id == input.launchID
                && (input.unitID != nil || $0.target?.id == target.id)
        }
    }
}
