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
    var inputs: [ConversationInput] = [] { didSet { persistDraft() } }
    private var inFlight: Set<String> = []
    var inspecting = false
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
                         slashDismissed: composerCommands.dismissed, failure: sendFailure, command: failedSendCommand, deliveredIDs: Array(deliveredQueueIDs), attachments: draftAttachments, attachmentFailure: attachmentFailure, attachmentCommand: attachmentCommand, inputs: inputs), key: key)
    }
    func selectDraft(_ target: TermTarget, store: AirshipStore) {
        drafts.configure(durable: !store.mock && durableDrafts)
        guard draftTarget != target.id else {
            draftSession = store.unitForDisplay(target)?.session_id ?? draftSession
            persistDraft(); return
        }
        persistDraft(); restoringDraft = true
        draftTarget = target.id
        let saved = drafts.get(target.id)
        draftSession = store.unitForDisplay(target)?.session_id ?? saved.session
        inputs = saved.inputs ?? []
        if !inFlight.contains(target.id) {
            for index in inputs.indices where inputs[index].phase == .submitting {
                inputs[index].phase = .unknown
                inputs[index].failure = .local("operation_outcome_unknown", "Message acceptance was interrupted", hint: "Inspect the host operation and queue before retrying.")
            }
        }
        deliveredQueueIDs = Set(saved.deliveredIDs ?? [])
        draftAttachments = saved.attachments ?? []; attachmentCommand = saved.attachmentCommand ?? []
        attachmentFailure = saved.attachmentFailure
        draft = saved.text; sendFailure = saved.failure; failedSendCommand = saved.command
        failedSendTargetID = saved.failure == nil ? nil : target.id
        composerCommands.invalidate(ComposerCommands.identity(target, store: store))
        composerCommands.selected = saved.slashSelection; composerCommands.dismissed = saved.slashDismissed
        interruptFailure = nil; interruptNotice = nil; queueFailure = nil; queueOverride = nil; editingMessage = nil
        restoringDraft = false
        persistDraft()
    }
    let composerCommands = ComposerCommands()
    private var previewSending = false
    var sending: Bool {
        get { previewSending || draftTarget.map { inFlight.contains($0) } == true }
        set { previewSending = newValue }
    }
    func isSending(_ target: TermTarget) -> Bool { inFlight.contains(target.id) }
    var sendFailure: Envelope? { didSet { persistDraft() } }
    var sendUncertain: Bool { inputs.contains(where: \.fenced) || ["operation_outcome_unknown", "terminal_delivery_unknown", "decision_delivery_unknown", "not_submitted"].contains(sendFailure?.code ?? "") }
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
    private var currentProjection: String?
    private var transcriptSession: String?
    private var followingIdentity: String?
    private var deferred: [TranscriptLine] = []
    private var reads: [UUID: Task<Envelope, Never>] = [:]
    private var queueRevisions: [String: Int] = [:]
    private var queueSnapshots: [String: MessageQueue] = [:]

    private func read(_ args: [String], host: String, store: AirshipStore) async -> Envelope {
        let id = UUID()
        let task = Task { await store.cli.run(args, host: host) }
        reads[id] = task
        defer { reads.removeValue(forKey: id) }
        return await withTaskCancellationHandler { await task.value } onCancel: { task.cancel() }
    }

    func projectionIdentity(_ target: TermTarget, store: AirshipStore) -> String {
        let unit = store.unitForDisplay(target)
        return target.id + "|" + (unit?.runtime ?? "") + "|" + (unit?.started.map { String($0) } ?? "")
    }

    func reconnect(_ target: TermTarget, store: AirshipStore) {
        guard stream == nil, !loading, contextSession == nil, store.active, store.chatVisible,
              store.terminal?.id == target.id, store.terminalModes[target.id] != true else { return }
        Task { await open(target, store: store, restarting: false) }
    }

    func sessionIdentity(_ target: TermTarget, store: AirshipStore) -> String {
        store.unitForDisplay(target)?.session_id
            ?? (draftTarget == target.id ? draftSession : nil) ?? ""
    }

    func close() { persistDraft(); token = UUID(); dialogToken = UUID(); for task in reads.values { task.cancel() }; reads.removeAll(); stream?.stop(); stream = nil; followingIdentity = nil; loading = false; loadingTail = false; paging = false; deferred = [] }
    func open(_ target: TermTarget, store: AirshipStore, restarting: Bool = true) async {
        guard store.active, store.terminal?.id == target.id, !target.isPane, store.terminalModes[target.id] != true else { return }
        selectDraft(target, store: store)
        let projection = projectionIdentity(target, store: store)
        let identity = projection + "|" + String(store.termGeneration)
        let expected = sessionIdentity(target, store: store)
        let changedSession = transcriptSession.map { !expected.isEmpty && $0 != expected } == true
        if !restarting, followingIdentity == identity, stream != nil, !changedSession, store.chatVisible { return }
        close()
        if currentProjection != projection || changedSession { history.reset(); transcriptSession = nil; find.close(); contextSession = nil; contextAnchor = nil; dialog = nil; dialogOutput = nil; dialogFailure = nil }
        currentTarget = target.id; currentProjection = projection
        guard store.chatVisible else { return }
        contextSession = nil; contextAnchor = nil
        let active = token
        followingIdentity = identity
        loading = true; ended = false; failure = nil; unavailable = nil
        command = ["transcript", target.target, "--tail", "200"]
        if store.mock {
            let result = await read(command, host: target.host, store: store)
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
        unavailable = page.unavailableMessage
        if page.reason == "runtime_unsupported" { close() }
        guard page.reason == nil else { return }
        let expected = sessionIdentity(target, store: store)
        guard expected.isEmpty || page.session_id == expected else {
            failure = .local("conversation_changed", "Conversation identity changed", hint: "Refresh the host and reconnect to its current conversation.")
            close(); return
        }
        transcriptSession = page.session_id
        if draftTarget == target.id { draftSession = page.session_id ?? draftSession; persistDraft() }
        history.replace(page)
        observeInputs(target: target)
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
            case .reset(let session):
                close()
                history.reset()
                transcriptSession = session
                Task { await open(target, store: store) }
                return
            case .failure(let error):
                command = ["transcript", target.target, "--tail", "200"] + (loading ? [] : ["--follow"])
                loading = false; failure = error
            case .ended:
                loading = false
                ended = true; stream = nil
            }
        }
        let existing = Set(history.items.map(\.id))
        let incoming = Set(events.map(\.id)).subtracting(existing).count
        let wouldOverflow = !history.browsing && history.items.count + incoming > ChatHistory.limit
        if wouldOverflow { Task { await latest(target, store: store) } }
        else { history.apply(events); observeInputs(target: target) }
    }
    func showHit(_ hit: HistoryHit, target: TermTarget, store: AirshipStore) async {
        close(); history.reset(); currentTarget = target.id; loading = true; failure = nil; ended = false
        contextSession = hit.session_id; contextAnchor = hit.event_id
        let active = token
        command = ["transcript", hit.unit, "--session", hit.session_id, "--around", hit.event_id, "--tail", "40"]
        let result = await read(command, host: hit.host, store: store)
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
        let result = await read(args, host: target.host, store: store)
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
        let result = await read(args, host: target.host, store: store)
        guard active == token else { return }
        paging = false
        if result.succeeded, let page = result.data(as: TranscriptPage.self) {
            history.apply(page.events ?? [], earlier: true); history.before = page.before; failure = nil
        } else { failure = result; command = args }
    }
    func full(_ event: TranscriptEvent, target: TermTarget, store: AirshipStore) async {
        let active = token, args = ["transcript", target.target, "--full", event.id] + (contextSession.map { ["--session", $0] } ?? [])
        let result = await read(args, host: target.host, store: store)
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
        let result = await read(["dialog", target.target], host: target.host, store: store)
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
        guard !store.mock, store.active, !inFlight.contains(target.id), !(drafts.get(target.id).inputs ?? []).contains(where: \.fenced) else { return }
        let args = ["send", target.target, "--text", text, "--queue"]
        let input = beginInput(target, text: text, attachments: [], command: args, store: store)
        await submit(input, target: target, store: store)
    }

    func canSubmit(_ target: TermTarget, store: AirshipStore) -> Bool {
        store.canCompose(target) && store.canSend(target) && !sendUncertain && store.historyHit == nil
            && !(queue(store.unitForDisplay(target)).messages ?? []).contains { $0.status == "delivery_unknown" }
            && contextSession == nil && draftTarget == target.id && !sending
            && store.sessions[target.id]?.busy != true && store.chatVisible && store.terminal?.id == target.id
            && (!draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !draftAttachments.isEmpty)
            && (!draft.hasPrefix("/") || composerCommands.isReady(for: ComposerCommands.identity(target, store: store)))
    }

    func send(_ target: TermTarget, store: AirshipStore) {
        guard canSubmit(target, store: store) else { return }
        let command = ComposerMatch.command(draft, in: composerCommands.rows)
        guard command?.behavior != "unsupported" else { return }
        let args = ["send", target.target, "--text", ComposerMatch.nativeText(draft, command: command)]
            + draftAttachments.flatMap(\.arguments) + (command?.behavior == "terminal" ? ["--draft"] : ["--queue"])
        let input = beginInput(target, text: draft, attachments: draftAttachments, command: args, store: store)
        if command?.behavior == "terminal" { store.terminalModes[target.id] = true }
        Task { await submit(input, target: target, store: store) }
    }

    private func beginInput(_ target: TermTarget, text: String, attachments: [DraftAttachment], command: [String], store: AirshipStore) -> ConversationInput {
        var saved = drafts.get(target.id)
        var input = ConversationInput(text: text, attachments: attachments, command: command, session: store.unitForDisplay(target)?.session_id)
        if let prior = saved.inputs?.last, prior.phase == .notAttempted, prior.operationID == nil, prior.messageID == nil,
           prior.text == text, prior.attachments == attachments, prior.command == command {
            input.id = prior.id
            saved.inputs?.removeLast()
        }
        store.sessions[target.id]?.markSubmitted()
        inFlight.insert(target.id)
        saved.inputs = (saved.inputs ?? []) + [input]
        if saved.text == text && (saved.attachments ?? []) == attachments { saved.text = ""; saved.attachments = [] }
        saved.failure = nil; saved.command = []
        drafts.put(saved, key: target.id)
        if draftTarget == target.id {
            restoringDraft = true
            inputs = saved.inputs ?? []
            if draft == text && draftAttachments == attachments { draft = ""; draftAttachments = [] }
            sendFailure = nil; failedSendCommand = []; failedSendTargetID = nil
            restoringDraft = false; persistDraft()
        }
        return input
    }

    private func submit(_ input: ConversationInput, target: TermTarget, store: AirshipStore) async {
        let scoped = input.attachments.map { URL(fileURLWithPath: $0.path) }.filter { $0.startAccessingSecurityScopedResource() }
        defer { scoped.forEach { $0.stopAccessingSecurityScopedResource() } }
        let result = await store.cli.run(input.command, host: target.host, timeout: input.attachments.isEmpty ? 30 : 660)
        inFlight.remove(target.id)
        var completed = drafts.get(target.id).inputs?.first(where: { $0.id == input.id }) ?? input
        completed.complete(result)
        let snapshots = [queueSnapshots[target.id], store.unitForDisplay(target)?.queue].compactMap { $0 }
        if let snapshot = snapshots.max(by: { ($0.revision ?? 0) < ($1.revision ?? 0) }),
           let message = snapshot.messages?.first(where: { completed.matches($0) }) { completed.observe(message, revision: snapshot.revision) }
        finishInput(completed, target: target)
        store.sessions[target.id]?.pendingText = ""
        store.refresh()
    }

    private func finishInput(_ input: ConversationInput, target: TermTarget) {
        var saved = drafts.get(target.id)
        var values = saved.inputs ?? []
        if let index = values.firstIndex(where: { $0.id == input.id }) { values[index] = input }
        else { values.append(input) }
        saved.inputs = values
        let latest = values.last
        saved.failure = latest?.failure; saved.command = latest?.failure == nil ? [] : latest?.command ?? []
        if input.phase == .notAttempted && saved.text.isEmpty && (saved.attachments ?? []).isEmpty && latest?.id == input.id {
            saved.text = input.text; saved.attachments = input.attachments
        }
        drafts.put(saved, key: target.id)
        guard draftTarget == target.id else { return }
        restoringDraft = true
        inputs = values; draft = saved.text; draftAttachments = saved.attachments ?? []
        failedSendCommand = saved.command; failedSendTargetID = input.failure == nil ? nil : target.id
        sendFailure = saved.failure
        if input.failure == nil { attachmentFailure = nil; attachmentCommand = [] }
        restoringDraft = false; persistDraft()
    }

    func inspectInput(_ input: ConversationInput, target: TermTarget, store: AirshipStore) async {
        guard !inspecting else { return }
        let reading = token
        inspecting = true
        defer { inspecting = false }
        var updated = input
        if let operation = input.operationID {
            let result = await read(["operation", "show", operation], host: target.host, store: store)
            guard store.active, reading == token, !Task.isCancelled else { return }
            if result.succeeded, let record = result.data?["operation"] {
                if record["phase"]?.string == "succeeded", let data = record["result"] { updated.complete(.success(data)) }
                else if ["accepted", "running", "waiting"].contains(record["phase"]?.string ?? "") { updated.phase = .accepted }
            } else if draftTarget == target.id { queueFailure = result; queueCommand = ["operation", "show", operation] }
        }
        let args = ["queue", "ls", target.target]
        let result = await read(args, host: target.host, store: store)
        guard store.active, reading == token, !Task.isCancelled else { return }
        if result.succeeded, let queue = result.data(as: MessageQueue.self) {
            if let message = queue.messages?.first(where: { updated.matches($0) }) { updated.observe(message, revision: queue.revision, authoritative: true) }
            if draftTarget == target.id { queueOverride = queue }
        } else if draftTarget == target.id { queueFailure = result; queueCommand = args }
        if !updated.fenced { updated.failure = nil }
        finishInput(updated, target: target)
    }

    func inspectQueue(_ target: TermTarget, store: AirshipStore) async {
        let active = token
        let result = await read(["queue", "ls", target.target], host: target.host, store: store)
        guard active == token, draftTarget == target.id else { return }
        if result.succeeded, let queue = result.data(as: MessageQueue.self) {
            queueOverride = queue; observeQueue(queue, target: target)
        } else { queueFailure = result; queueCommand = ["queue", "ls", target.target] }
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
        guard (snapshot.revision ?? 0) >= (queueRevisions[target.id] ?? 0) else { return }
        queueRevisions[target.id] = snapshot.revision ?? 0
        queueSnapshots[target.id] = snapshot
        let oldest = history.items.compactMap { $0.event.ts }.min()
        let users = history.items.filter { $0.event.kind == "user" }.map { (text: $0.event.text ?? "", ts: $0.event.ts) }
        let acknowledged = snapshot.acknowledgedIDs(known: deliveredQueueIDs, userMessages: users, oldest: oldest)
        if acknowledged != deliveredQueueIDs { deliveredQueueIDs = acknowledged; persistDraft() }
        for index in inputs.indices {
            if let message = snapshot.messages?.first(where: { inputs[index].matches($0) }) { inputs[index].observe(message, revision: snapshot.revision) }
        }
        if inputs.last?.failure == nil && !inputs.contains(where: \.fenced) { sendFailure = nil }
        observeInputs(target: target)
    }
    private func observeInputs(target: TermTarget) {
        guard currentTarget == target.id, draftTarget == target.id, contextSession == nil else { return }
        for index in inputs.indices where inputs[index].phase == .delivered && inputs[index].transcriptEvent == nil {
            guard let session = transcriptSession, let created = inputs[index].hostCreated, inputs[index].session == session else { continue }
            let text = inputs[index].queuedText ?? inputs[index].text
            let attachments = inputs[index].queuedAttachments?.map(\.name) ?? inputs[index].attachments.map { Optional($0.name) }
            if let event = history.items.first(where: { $0.event.kind == "user" && $0.event.text == text && ($0.event.ts ?? 0) >= created && ($0.event.attachments ?? []).map(\.name) == attachments }) {
                inputs[index].transcriptEvent = event.id; inputs[index].session = session
            }
        }
    }
    func visibleInputs(_ unit: Unit?) -> [ConversationInput] {
        inputs.filter { input in input.transcriptEvent == nil && input.phase != .cancelled && !(queue(unit).messages ?? []).contains(where: { input.matches($0) }) }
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
            if result.succeeded {
                queueOverride = result.data(as: MessageQueue.self); editingMessage = nil
                if action == "cancel", let message {
                    for index in inputs.indices where inputs[index].matches(message) { inputs[index].phase = .cancelled; inputs[index].failure = nil }
                }
                if let queueOverride { observeQueue(queueOverride, target: target) }
            }
            else {
                queueFailure = result
                let fresh = await store.cli.run(["queue", "ls", target.target], host: target.host)
                guard draftTarget == target.id else { return }
                if fresh.succeeded { queueOverride = fresh.data(as: MessageQueue.self); queueEditRevision = queueOverride?.revision }
            }
        }
    }

}
