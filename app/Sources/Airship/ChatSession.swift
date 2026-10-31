import Foundation
import Observation

@MainActor @Observable final class ChatSession {
    let history = ChatHistory()
    let find = ConversationFind()
    var contextSession: String?
    var contextAnchor: String?
    var loading = false
    var paging = false
    var selectedToolID: String?
    var failure: Envelope?
    var command: [String] = []
    var unavailable: String?
    var ended = false
    var draft = "" { didSet { if !restoringDraft { composerCommands.selected = 0; composerCommands.dismissed = nil }; persistDraft() } }
    var draftAttachments: [DraftAttachment] = [] { didSet { persistDraft() } }
    var attachmentFailure: Envelope? { didSet { persistDraft() } }
    var attachmentCommand: [String] = []
    private let drafts: ConversationDrafts
    private let durableDrafts: Bool
    init(draftPreferences: UserDefaults = .standard, durableDrafts: Bool = true) {
        drafts = ConversationDrafts(defaults: draftPreferences); self.durableDrafts = durableDrafts
    }
    private var draftTarget: String?
    private var draftSession: String?
    private var restoringDraft = false
    var interrupting = false
    var interruptFailure: Envelope?
    var interruptNotice: String?
    var queueFailure: Envelope?
    var queueCommand: [String] = []
    var queueBusy = false
    var deliveredQueueIDs = Set<String>()
    var queueOverride: MessageQueue?
    var editingMessage: QueuedMessage?
    var queueEditText = ""
    var queueEditRevision: Int?
    func attachments(for target: TermTarget) -> [DraftAttachment] {
        draftTarget == target.id ? draftAttachments : drafts.get(target.id).attachments ?? []
    }
    func keepAttachment(_ item: DraftAttachment, target: TermTarget) {
        if draftTarget == target.id { draftAttachments.append(item) }
        else {
            var saved = drafts.get(target.id); saved.attachments = (saved.attachments ?? []) + [item]
            drafts.put(saved, key: target.id)
        }
    }
    func attachmentFailed(_ failure: Envelope, command: [String], target: TermTarget) {
        if draftTarget == target.id { attachmentCommand = command; attachmentFailure = failure }
        else {
            var saved = drafts.get(target.id); saved.attachmentCommand = command; saved.attachmentFailure = failure
            drafts.put(saved, key: target.id)
        }
    }
    func persistDraft() {
        guard !restoringDraft, let key = draftTarget else { return }
        drafts.put(.init(text: draft, session: draftSession, slashSelection: composerCommands.selected,
                         slashDismissed: composerCommands.dismissed, failure: sendFailure, command: failedSendCommand, deliveredIDs: Array(deliveredQueueIDs), attachments: draftAttachments, attachmentFailure: attachmentFailure, attachmentCommand: attachmentCommand), key: key)
    }
    func selectDraft(_ target: TermTarget, store: AirshipStore) {
        drafts.configure(durable: !store.mock && durableDrafts)
        guard draftTarget != target.id else {
            draftSession = store.units.first { $0.0 == target.host && $0.1.displayName == target.target }?.1.session_id ?? draftSession
            persistDraft(); return
        }
        persistDraft(); restoringDraft = true
        draftTarget = target.id
        let saved = drafts.get(target.id)
        draftSession = store.units.first { $0.0 == target.host && $0.1.displayName == target.target }?.1.session_id
        deliveredQueueIDs = Set(saved.deliveredIDs ?? [])
        draftAttachments = saved.attachments ?? []; attachmentCommand = saved.attachmentCommand ?? []
        attachmentFailure = saved.attachmentFailure
        draft = saved.text; sendFailure = saved.failure; failedSendCommand = saved.command
        failedSendTargetID = saved.failure == nil ? nil : target.id
        composerCommands.invalidate(ComposerCommands.identity(target, store: store))
        composerCommands.selected = saved.slashSelection; composerCommands.dismissed = saved.slashDismissed
        interruptFailure = nil; interruptNotice = nil; queueFailure = nil; queueOverride = nil; editingMessage = nil
        restoringDraft = false
    }
    let composerCommands = ComposerCommands()
    var sending = false
    var sendFailure: Envelope? { didSet { persistDraft() } }
    var sendUncertain: Bool { ["operation_outcome_unknown", "terminal_delivery_unknown", "decision_delivery_unknown"].contains(sendFailure?.code ?? "") }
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
    private var followingIdentity: String?
    private var deferred: [TranscriptLine] = []

    func resumeFirstReply(_ target: TermTarget, store: AirshipStore) {
        guard store.active, stream == nil, !loading, store.terminal?.id == target.id, store.chatVisible,
              store.terminalModes[target.id] != true, awaitingFirst(target, store: store) else { return }
        Task { await open(target, store: store, restarting: false) }
    }

    func sessionIdentity(_ target: TermTarget, store: AirshipStore) -> String {
        store.units.first { $0.0 == target.host && $0.1.displayName == target.target }?.1.session_id
            ?? (draftTarget == target.id ? draftSession : nil) ?? ""
    }

    func close() { persistDraft(); token = UUID(); dialogToken = UUID(); stream?.stop(); stream = nil; followingIdentity = nil; loading = false; loadingTail = false; paging = false; deferred = [] }
    func open(_ target: TermTarget, store: AirshipStore, restarting: Bool = true) async {
        guard store.active, store.terminal?.id == target.id, !target.isPane, store.terminalModes[target.id] != true else { return }
        selectDraft(target, store: store)
        let identity = target.id + "|" + sessionIdentity(target, store: store) + "|" + String(store.termGeneration)
        if !restarting, followingIdentity == identity, stream != nil, store.chatVisible { return }
        close()
        if currentTarget != target.id { history.reset(); find.close(); contextSession = nil; contextAnchor = nil; currentTarget = target.id; dialog = nil; dialogOutput = nil; dialogFailure = nil }
        guard store.chatVisible else { return }
        contextSession = nil; contextAnchor = nil
        let active = token
        followingIdentity = identity
        loading = true; ended = false; failure = nil; unavailable = nil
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
    func awaitingFirst(_ target: TermTarget, store: AirshipStore) -> Bool {
        history.items.isEmpty && store.sessions[target.id]?.awaitingSince.map { Date().timeIntervalSince($0) < 120 } == true
    }
    private func apply(_ page: TranscriptPage, target: TermTarget, store: AirshipStore) {
        loading = false
        let fresh = store.sessions[target.id]?.submitted == false || awaitingFirst(target, store: store)
        // ASSUMED(A fresh idle launch keeps its composer while the first transcript is created.)
        unavailable = fresh && page.reason != "runtime_unsupported" ? nil : page.unavailableMessage
        if unavailable != nil { close() }
        history.replace(page)
        if !history.items.isEmpty { store.sessions[target.id]?.awaitingSince = nil; store.sessions[target.id]?.pendingText = "" }
        if store.mock, let state = store.findPreview {
            find.show(); find.query = state == "zero" ? "unmatched phrase" : state == "one" ? "Conversation started" : "retry"
            find.update(history.items, scroll: true)
            if ["earlier", "loading", "error"].contains(state) {
                find.earlier = true; find.history.query = "retry"
                if state == "loading" { find.history.loading = true }
                else {
                    (store.cli as? MockCLI)?.useSearchFixture(state == "error" ? "search-error" : "search")
                    Task { await find.history.run(store: store, target: target) }
                }
            }
        }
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
                let freshEmpty = (store.sessions[target.id]?.submitted == false || awaitingFirst(target, store: store)) && history.items.isEmpty && failure == nil
                ended = !freshEmpty; stream = nil
            }
        }
        if !events.isEmpty { store.sessions[target.id]?.awaitingSince = nil; store.sessions[target.id]?.pendingText = "" }
        let existing = Set(history.items.map(\.id))
        let incoming = Set(events.map(\.id)).subtracting(existing).count
        let wouldOverflow = !history.browsing && history.items.count + incoming > ChatHistory.limit
        if wouldOverflow { Task { await latest(target, store: store) } }
        else { history.apply(events) }
    }
    func showHit(_ hit: HistoryHit, target: TermTarget, store: AirshipStore) async {
        close(); history.reset(); currentTarget = target.id; loading = true; failure = nil; ended = false
        contextSession = hit.session_id; contextAnchor = hit.event_id
        let active = token
        command = ["transcript", hit.unit, "--session", hit.session_id, "--around", hit.event_id, "--tail", "40"]
        let result = await store.cli.run(command, host: hit.host)
        guard active == token, store.terminal?.id == target.id else { return }
        loading = false
        if result.succeeded, let page = result.data(as: TranscriptPage.self) {
            history.replace(page); history.browsing = true; find.update(history.items)
            find.selected = find.matches.firstIndex { $0.event == hit.event_id } ?? 0; find.revision += 1
        } else { failure = result }
    }
    func latest(_ target: TermTarget, store: AirshipStore) async {
        if contextSession != nil { store.historyHit = nil; await open(target, store: store); return }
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
        let args = ["transcript", target.target, "--tail", "100", "--before", before] + (contextSession.map { ["--session", $0] } ?? [])
        let result = await store.cli.run(args, host: target.host)
        guard active == token else { return }
        paging = false
        if result.succeeded, let page = result.data(as: TranscriptPage.self) {
            history.apply(page.events ?? [], earlier: true); history.before = page.before; failure = nil
        } else { failure = result; command = args }
    }
    func full(_ event: TranscriptEvent, target: TermTarget, store: AirshipStore) async {
        let active = token, args = ["transcript", target.target, "--full", event.id] + (contextSession.map { ["--session", $0] } ?? [])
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
        guard store.terminal?.id == target.id, !target.isPane, store.terminalModes[target.id] != true else { return }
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
    func keepFirstDraft(_ text: String, target: TermTarget, store: AirshipStore) {
        drafts.configure(durable: !store.mock && durableDrafts)
        var saved = drafts.get(target.id); saved.text = text
        drafts.put(saved, key: target.id)
        if store.terminal?.id == target.id { selectDraft(target, store: store); draft = text }
    }

    func sendFirst(_ target: TermTarget, text: String, store: AirshipStore) async {
        guard !store.mock, !sending else { return }
        store.sessions[target.id]?.markSubmitted()
        sending = true
        _ = await store.cli.run(["wait", target.target, "--until", "ready", "--timeout", "45"], host: target.host, timeout: 50)
        let args = ["send", target.target, "--text", text, "--queue"]
        let result = await store.cli.run(args, host: target.host, timeout: 30)
        sending = false; store.refresh()
        var saved = drafts.get(target.id)
        if result.succeeded {
            if saved.text == text { saved.text = "" }
            saved.failure = nil; saved.command = []
        } else {
            saved.failure = result; saved.command = args
            store.sessions[target.id]?.pendingText = ""; store.sessions[target.id]?.awaitingSince = nil
        }
        drafts.put(saved, key: target.id)
        guard draftTarget == target.id else { return }
        if result.succeeded {
            if draft == text { draft = "" }
            sendFailure = nil
            if result.data?["result"]?.string == "queued" {
                let listed = await store.cli.run(["queue", "ls", target.target], host: target.host)
                if draftTarget == target.id, listed.succeeded { queueOverride = listed.data(as: MessageQueue.self) }
            }
            if stream == nil, store.terminal?.id == target.id, store.chatVisible { await open(target, store: store, restarting: false) }
        } else { failedSendCommand = args; failedSendTargetID = target.id; sendFailure = result }
    }

    func send(_ target: TermTarget, store: AirshipStore) {
        guard store.canCompose(target), store.canSend(target), !sendUncertain, store.historyHit == nil, contextSession == nil, draftTarget == target.id, !loading, !sending, store.sessions[target.id]?.busy != true, store.chatVisible, store.terminal?.id == target.id, (!draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !draftAttachments.isEmpty) else { return }
        guard !draft.hasPrefix("/") || composerCommands.isReady(for: ComposerCommands.identity(target, store: store)) else { return }
        let original = draft, originalAttachments = draftAttachments, activeTarget = target.id
        let command = ComposerMatch.command(draft, in: composerCommands.rows)
        guard command?.behavior != "unsupported" else { return }
        let text = ComposerMatch.nativeText(draft, command: command)
        // Freeze replacement synchronously, before the ready gate can receive input.
        store.sessions[target.id]?.markSubmitted(); sending = true
        if command?.behavior == "terminal" { store.terminalModes[target.id] = true }
        Task {
            let scoped = originalAttachments.map { URL(fileURLWithPath: $0.path) }.filter { $0.startAccessingSecurityScopedResource() }
            defer { scoped.forEach { $0.stopAccessingSecurityScopedResource() } }
            let args = ["send", target.target, "--text", text] + originalAttachments.flatMap(\.arguments) + (command?.behavior == "terminal" ? ["--draft"] : ["--queue"])
            let result = await store.cli.run(args, host: target.host, timeout: originalAttachments.isEmpty ? 30 : 660)
            sending = false; store.refresh()
            var saved = drafts.get(activeTarget)
            if result.succeeded {
                if saved.text == original && (saved.attachments ?? []) == originalAttachments { saved.text = ""; saved.attachments = []; saved.slashDismissed = nil; saved.slashSelection = 0 }
                saved.failure = nil; saved.command = []; saved.attachmentFailure = nil; saved.attachmentCommand = []
            } else { saved.failure = result; saved.command = args }
            drafts.put(saved, key: activeTarget)
            guard draftTarget == activeTarget else { return }
            if result.succeeded {
                failedSendCommand = []; failedSendTargetID = nil; sendFailure = nil; attachmentFailure = nil; if draft == original && draftAttachments == originalAttachments { draftAttachments = []; draft = "" }
                guard store.terminal?.id == target.id else { return }
                if result.data?["result"]?.string == "queued" {
                    let listed = await store.cli.run(["queue", "ls", target.target], host: target.host)
                    guard draftTarget == target.id, store.terminal?.id == target.id else { return }
                    if listed.succeeded, let queue = listed.data(as: MessageQueue.self), (queue.revision ?? 0) >= (queueOverride?.revision ?? 0) { queueOverride = queue }
                    else if !listed.succeeded { queueFailure = listed; queueCommand = ["queue", "ls", target.target] }
                }
                if stream == nil && store.chatVisible && store.terminalModes[target.id] != true { await open(target, store: store) }
            }
            else { failedSendCommand = args; failedSendTargetID = target.id; sendFailure = result }
        }
    }
    func interrupt(_ target: TermTarget, store: AirshipStore) {
        guard store.canCompose(target), contextSession == nil, !interrupting, store.terminal?.id == target.id else { return }
        interrupting = true; interruptFailure = nil
        Task {
            let result = await store.cli.run(["interrupt", target.target], host: target.host)
            interrupting = false; store.refresh()
            guard draftTarget == target.id else { return }
            if result.succeeded {
                interruptNotice = result.data?["result"]?.string == "not_working" ? "Turn already finished" : "Turn interrupted"
            } else { interruptFailure = result }
        }
    }
    func observeQueue(_ snapshot: MessageQueue, target: TermTarget) {
        guard contextSession == nil, currentTarget == target.id, draftTarget == target.id else { return }
        let oldest = history.items.compactMap { $0.event.ts }.min()
        let users = history.items.filter { $0.event.kind == "user" }.map { (text: $0.event.text ?? "", ts: $0.event.ts) }
        let acknowledged = snapshot.acknowledgedIDs(known: deliveredQueueIDs, userMessages: users, oldest: oldest)
        if acknowledged != deliveredQueueIDs { deliveredQueueIDs = acknowledged; persistDraft() }
    }
    func queue(_ unit: Unit?) -> MessageQueue { queueOverride ?? unit?.queue ?? MessageQueue() }
    func changeQueue(_ action: String, message: QueuedMessage? = nil, order: [String] = [], revision: Int? = nil, target: TermTarget, store: AirshipStore) {
        guard store.canCompose(target), !queueBusy else { return }
        let unit = store.units.first { $0.0 == target.host && $0.1.displayName == target.target }?.1
        let snapshot = queue(unit)
        let args = ["queue", action, target.target] + (action == "reorder" ? order : [message?.id ?? ""])
            + ["--revision", String(revision ?? snapshot.revision ?? 0)] + (action == "edit" ? ["--text", queueEditText] : [])
        queueBusy = true; queueFailure = nil; queueCommand = args
        Task {
            let result = await store.cli.run(args, host: target.host)
            store.refresh(); queueBusy = false
            guard draftTarget == target.id else { return }
            if result.succeeded { queueOverride = result.data(as: MessageQueue.self); editingMessage = nil }
            else {
                queueFailure = result
                let fresh = await store.cli.run(["queue", "ls", target.target], host: target.host)
                guard draftTarget == target.id else { return }
                if fresh.succeeded { queueOverride = fresh.data(as: MessageQueue.self); queueEditRevision = queueOverride?.revision }
            }
        }
    }

}
