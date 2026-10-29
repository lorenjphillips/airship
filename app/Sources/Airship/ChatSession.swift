import Foundation
import Observation

@MainActor @Observable final class ChatSession {
    let history = ChatHistory()
    var loading = false
    var paging = false
    var selectedToolID: String?
    var failure: Envelope?
    var command: [String] = []
    var ended = false
    var draft = ""
    let composerCommands = ComposerCommands()
    var sending = false
    var sendFailure: Envelope?
    var failedSendCommand: [String] = []
    var dialogOutput: String?
    var failedSendTargetID: String?
    var dialog: Blocked?
    var dialogFailure: Envelope?
    private var stream: Transcript?
    private var token = UUID()
    private var loadingTail = false
    private var dialogToken = UUID()
    private var currentTarget: String?
    private var deferred: [TranscriptLine] = []

    func close() { token = UUID(); stream?.stop(); stream = nil; loading = false; loadingTail = false; paging = false; deferred = [] }
    func open(_ target: TermTarget, store: AirshipStore) async {
        guard store.terminal?.id == target.id else { return }
        close()
        if currentTarget != target.id { history.reset(); currentTarget = target.id; sendFailure = nil; dialog = nil; dialogOutput = nil; dialogFailure = nil }
        guard store.chatVisible else { return }
        let active = token
        loading = true; ended = false; failure = nil
        command = ["transcript", target.target, "--tail", "200"]
        if store.mock {
            let result = await store.cli.run(command, host: target.host)
            guard active == token, store.terminal?.id == target.id, store.chatVisible else { return }
            loading = false
            if result.succeeded, let page = result.data(as: TranscriptPage.self) { apply(page, target: target, store: store) }
            else { failure = result }
            return
        }
        guard let path = store.cli.path else {
            loading = false; failure = .local("cli_missing", "airship CLI not found", hint: "Choose the CLI path in Settings."); return
        }
        let follower = Transcript(path: path, target: target, loadTail: true) { [weak self, weak store] lines in
            guard let self, let store, active == self.token, store.chatVisible else { return }
            if self.loadingTail { self.deferred = Array((self.deferred + lines).suffix(ChatHistory.limit)); return }
            self.consume(lines, target: target, store: store)
        }
        stream = follower; follower.start()
    }
    private func apply(_ page: TranscriptPage, target: TermTarget, store: AirshipStore) {
        loading = false
        let fresh = store.sessions[target.id]?.submitted == false
        if page.session_id == nil && (page.events ?? []).isEmpty && !fresh {
            close(); store.terminalModes[target.id] = true; return
        }
        history.replace(page)
    }

    private func consume(_ lines: [TranscriptLine], target: TermTarget, store: AirshipStore) {
        var events: [TranscriptEvent] = []
        for line in lines {
            switch line {
            case .page(let page): apply(page, target: target, store: store)
            case .event(let event): events.append(event)
            case .reset:
                history.reset()
                Task { await open(target, store: store) }
                return
            case .failure(let error):
                command = ["transcript", target.target, "--tail", "200"] + (loading ? [] : ["--follow"])
                loading = false; failure = error
            case .ended:
                loading = false
                let freshEmpty = store.sessions[target.id]?.submitted == false && history.items.isEmpty && failure == nil
                ended = !freshEmpty; stream = nil
            }
        }
        let existing = Set(history.items.map(\.id))
        let incoming = Set(events.map(\.id)).subtracting(existing).count
        let wouldOverflow = !history.browsing && history.items.count + incoming > ChatHistory.limit
        if wouldOverflow { Task { await latest(target, store: store) } }
        else { history.apply(events) }
    }
    func latest(_ target: TermTarget, store: AirshipStore) async {
        guard !loadingTail, store.chatVisible else { return }
        loadingTail = true; let active = token
        let args = ["transcript", target.target, "--tail", "200"]
        let result = await store.cli.run(args, host: target.host)
        guard active == token else { return }
        loadingTail = false
        if result.succeeded, let page = result.data(as: TranscriptPage.self) { history.replace(page); failure = nil }
        else { failure = result; command = args }
        let queued = deferred; deferred = []; consume(queued, target: target, store: store)
    }
    func earlier(_ target: TermTarget, store: AirshipStore) async {
        guard !paging, let before = history.before, store.chatVisible else { return }
        paging = true; history.browsing = true; let active = token
        let args = ["transcript", target.target, "--tail", "100", "--before", before]
        let result = await store.cli.run(args, host: target.host)
        guard active == token else { return }
        paging = false
        if result.succeeded, let page = result.data(as: TranscriptPage.self) {
            history.apply(page.events ?? [], earlier: true); history.before = page.before; failure = nil
        } else { failure = result; command = args }
    }
    func full(_ event: TranscriptEvent, target: TermTarget, store: AirshipStore) async {
        let active = token, args = ["transcript", target.target, "--full", event.id]
        let result = await store.cli.run(args, host: target.host)
        guard active == token else { return }
        if result.succeeded {
            failure = nil
            if let event = result.data(as: TranscriptEvent.self) { history.apply([event]) }
            else if let page = result.data(as: TranscriptPage.self) { history.apply(page.events ?? []) }
        }
        else { failure = result; command = args }
    }
    func clearDialog() {
        dialogToken = UUID(); dialog = nil; dialogOutput = nil; dialogFailure = nil
    }
    func readDialog(_ target: TermTarget, blocked: Blocked?, store: AirshipStore) async {
        guard store.terminal?.id == target.id else { return }
        guard let blocked, store.chatVisible else { clearDialog(); return }
        guard store.units.first(where: { $0.0 == target.host && $0.1.displayName == target.target })?.1.blocked?.fingerprint == blocked.fingerprint else { return }
        dialogToken = UUID(); let reading = dialogToken
        // Keep the current card during a read; a refresh must not flash it away.
        if dialog?.fingerprint != blocked.fingerprint { dialog = blocked; dialogOutput = nil }
        dialogFailure = nil
        let result = await store.cli.run(["dialog", target.target], host: target.host)
        guard reading == dialogToken, store.terminal?.id == target.id, store.chatVisible else { return }
        if result.succeeded {
            dialog = result.data?["blocked"]?.decode(Blocked.self)
            dialogOutput = result.data?["screen_tail"]?.string
        } else { dialogFailure = result }
    }
    func send(_ target: TermTarget, store: AirshipStore) {
        guard !loading, !sending, store.sessions[target.id]?.busy != true, store.chatVisible, store.terminal?.id == target.id, !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        guard !draft.hasPrefix("/") || composerCommands.isReady(for: ComposerCommands.identity(target, store: store)) else { return }
        let original = draft, activeTarget = currentTarget
        let command = ComposerMatch.command(draft, in: composerCommands.rows)
        guard command?.behavior != "unsupported" else { return }
        let text = ComposerMatch.nativeText(draft, command: command)
        // Freeze replacement synchronously, before the ready gate can receive input.
        store.sessions[target.id]?.markSubmitted(); sending = true
        if command?.behavior == "terminal" { store.terminalModes[target.id] = true }
        Task {
            let args = ["send", target.target, "--text", text] + (command?.behavior == "terminal" ? ["--draft"] : [])
            let result = await store.cli.run(args, host: target.host)
            sending = false; store.refresh()
            guard currentTarget == activeTarget, store.terminal?.id == target.id else { return }
            if result.succeeded {
                sendFailure = nil; if draft == original { draft = "" }
                if stream == nil && store.chatVisible && store.terminalModes[target.id] != true { await open(target, store: store) }
            }
            else { sendFailure = result; failedSendCommand = args; failedSendTargetID = target.id }
        }
    }
}
