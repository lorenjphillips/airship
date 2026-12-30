import Foundation

struct ChatDialogRequest: Equatable {
    let projection: String
    let session: String?
    let generation: Int
    let epoch: Int
    let kind: String?
    let fingerprint: String?

    @MainActor init?(_ target: TermTarget, store: AirshipStore) {
        guard store.active, store.terminal?.id == target.id, !target.isPane, store.sessionSurfaceVisible,
              !store.showsTerminal(target), store.historyHit == nil, store.isAnswering(target.host),
              let unit = store.unit(target.host, target.target), !unit.isCommand, !(unit.isFinished && unit.isLane),
              unit.conversationBinding == store.unitForDisplay(target)?.conversationBinding,
              let blocked = unit.blocked, blocked.kind != "limit" else { return nil }
        projection = store.chat.projectionIdentity(target, store: store)
        session = unit.session_id
        generation = store.termGeneration
        epoch = store.chat.dialogEpoch
        kind = blocked.kind
        fingerprint = blocked.fingerprint
    }
}

extension ChatSession {
    var showsDialog: Bool { dialogRequest != nil || dialog != nil || dialogOutput != nil || dialogFailure != nil }

    func clearDialog() {
        dialogTask?.cancel()
        dialogTask = nil
        if dialogRequest != nil { dialogEpoch += 1 }
        dialogRequest = nil
        dialog = nil
        dialogOutput = nil
        dialogFailure = nil
    }

    func readDialog(_ target: TermTarget, blocked retry: Blocked? = nil, store: AirshipStore) async {
        guard !Task.isCancelled, store.chat === self, store.terminal?.id == target.id else { return }
        guard let request = ChatDialogRequest(target, store: store), let blocked = store.unit(target.host, target.target)?.blocked else {
            if showsDialog { clearDialog() }
            return
        }
        if let retry {
            guard retry.fingerprint == request.fingerprint else { return }
        } else if request == dialogRequest { return }
        dialogTask?.cancel()
        dialogTask = nil
        if dialogRequest != request || dialog?.fingerprint != request.fingerprint {
            dialog = blocked
            dialogOutput = nil
        }
        dialogRequest = request
        dialogFailure = nil
        guard blocked.kind != "input_held" else { return }
        let args = ["dialog", requestTarget(target, store: store)]
        let read = Task { await store.cli.run(args, host: target.host) }
        dialogTask = read
        let result = await withTaskCancellationHandler { await read.value } onCancel: { read.cancel() }
        guard dialogTask == read else { return }
        dialogTask = nil
        guard !Task.isCancelled, store.chat === self, request == ChatDialogRequest(target, store: store) else {
            dialogRequest = nil
            return
        }
        if result.succeeded {
            dialog = result.data?["blocked"]?.decode(Blocked.self)
            dialogOutput = result.data?["screen_tail"]?.string
        } else { dialogFailure = result }
    }
}
