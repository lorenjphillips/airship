import SwiftUI

extension AirshipStore {
    func composerState(_ target: TermTarget) -> ComposerState {
        let displayed = unitForDisplay(target), reachable = canMutate(target.host)
        let state = ComposerState(displayed, reachable: reachable, connecting: isConnecting(target.host))
        guard reachable, [.ready, .moving, .stopped].contains(state) else { return state }
        guard let live = unit(target.host, target.target), live.unit_id == displayed?.unit_id else { return .missing }
        return state
    }

    func composerMessage(_ target: TermTarget, state: ComposerState) -> String? {
        if state == .finished, let hold = unitForDisplay(target).flatMap({ LaneHold($0) }), hold.needsRestart {
            return hold.label + ". This run can't receive messages."
        }
        let move = unitForDisplay(target)?.move
        let arriving = ["dest", "destination"].contains(move?.role ?? "")
        let destination = move?.to ?? (arriving ? target.host : move?.peer)
        return state.message(host: label(target.host), destination: destination.map { label($0) } ?? "another host")
    }

    func composerActions(_ target: TermTarget) -> [ComposerAction] {
        composerState(target).actions(orchestrator: messageableParent(target) != nil)
    }

    func composerActionEnabled(_ action: ComposerAction, _ target: TermTarget) -> Bool {
        action != .restart || canMutate(target.host)
    }

    func messageableParent(_ target: TermTarget) -> (host: String, unit: Unit)? {
        guard var unit = unitForDisplay(target) else { return nil }
        var host = target.host, seen = Set<String>()
        while let raw = unit.parent, !raw.isEmpty, seen.insert(host + "|" + raw).inserted {
            let parts = raw.split(separator: ":", maxSplits: 1).map(String.init)
            let home = parts.count == 2 ? parts[0] : host, reference = parts.last ?? raw
            guard let next = units.first(where: { $0.0 == home && [$0.1.unit_id, $0.1.displayName].contains(reference) })
                    ?? units.first(where: { $0.1.unit_id == reference }) else { return nil }
            if next.1.isTypeable { return (next.0, next.1) }
            (host, unit) = next
        }
        return nil
    }

    func performComposerAction(_ action: ComposerAction, _ target: TermTarget) {
        guard composerActionEnabled(action, target) else { return }
        switch action {
        case .messageOrchestrator:
            guard let parent = messageableParent(target) else { return }
            terminalModes[parent.host + "|" + parent.unit.displayName] = false
            ShellState.shared.activate(RowID.unit(host: parent.host, name: parent.unit.displayName).key, self, focusTerminal: true)
        case .restart: perform(["restart", unitForDisplay(target)?.commandTarget ?? target.target], host: target.host)
        case .retry: recoverConnection(target.host)
        case .openTerminal: terminalModes[target.id] = true
        }
    }
}

struct ComposerNotice: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget

    var body: some View {
        if let message = store.composerMessage(term, state: store.composerState(term)) {
            HStack(spacing: Space.x8) {
                Text(message).textStyle(.caption).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: Space.x8)
                ForEach(store.composerActions(term)) { action in
                    AButton(action.rawValue, size: .sm) { store.performComposerAction(action, term) }
                        .disabled(!store.composerActionEnabled(action, term))
                }
            }
        }
    }
}
