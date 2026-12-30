import Foundation
import Observation
@MainActor @Observable final class ChatSession {
    private let timeline = ChatTimeline()
    var history: ChatHistory { timeline.history }
    func activateHistory(_ target: TermTarget, store: AirshipStore) {
        if timeline.activate(target, unit: store.unitForDisplay(target)) { transcriptSession = history.session; loading = history.items.isEmpty }
    }
    let find = ConversationFind()
    var contextSession: String?
    var contextAnchor: String?
    var loading = false
    var paging = false
    var selectedToolID: String?
    var failure: Envelope?
    var command: [String] = []
    var unavailable: String?
    private var unavailableReason: String?
    private var boundSession: String?
    var awaitingFirstTranscript: Bool {
        ["session_unknown", "transcript_missing"].contains(unavailableReason ?? "") && boundSession == nil
            && history.items.isEmpty && !inputs.contains { $0.phase == .delivered && !$0.isControlled && !$0.placesDraft && $0.binding.sameConversation(as: draftBinding) }
            && !(queue(nil).messages ?? []).contains { $0.status == "delivered" && $0.control_receipt == nil && !isDraftPlacement($0) && isCurrentConversation($0) }
    }
    var ended = false
    var draft = "" { didSet { if !restoringDraft { composerCommands.selected = 0; composerCommands.dismissed = nil }; persistDraft() } }
    var draftAttachments: [DraftAttachment] = [] { didSet { persistDraft() } }
    var attachmentFailure: Envelope? { didSet { persistDraft() } }
    var attachmentCommand: [String] = []
    private let drafts: ConversationDrafts
    private let durableDrafts: Bool
    let attachmentDirectory: URL
    init(draftPreferences: UserDefaults = .standard, durableDrafts: Bool = true, attachmentDirectory: URL = AirshipPaths.support.appendingPathComponent("ComposerAttachments", isDirectory: true)) {
        drafts = ConversationDrafts(defaults: draftPreferences); self.durableDrafts = durableDrafts
        self.attachmentDirectory = attachmentDirectory
    }
    private var draftTarget: String?
    private(set) var draftKey: String?
    private var draftTitle: String?
    private var draftBinding = ConversationBinding()
    private var storageKeys: [String: String] = [:]
    func key(_ target: TermTarget) -> String { storageKeys[target.id] ?? target.id }
    func requestTarget(_ target: TermTarget, store: AirshipStore) -> String { store.unitForDisplay(target)?.unit_id ?? target.target }
    private var draftSession: String?
    private var restoringDraft = false
    var inputs: [ConversationInput] = [] {
        didSet {
            if inputs != oldValue { cachedQueueProjection = nil }
            persistDraft()
        }
    }
    @ObservationIgnored private var cachedQueueProjection: (key: QueueProjection.Key, value: QueueProjection)?
    private var inFlight: Set<String> = []
    var inspecting = false
    var interrupting = false
    var interruptFailure: Envelope?
    var interruptFeedback: InterruptFeedback?
    var queueFailure: Envelope?; let omittedQueue = OmittedQueueReads()
    var queueCommand: [String] = []
    var queueBusy = false
    var editingMessage: QueuedMessage?
    var queueEditText = ""
    var queueEditRevision: Int?; var queueEdits: [String: QueueEdit] = [:]
    func attachmentScope(_ target: TermTarget, store: AirshipStore) -> String {
        if store.terminal?.id == target.id { selectDraft(target, store: store) }
        return key(target)
    }
    func attachments(for target: TermTarget, scope: String? = nil) -> [DraftAttachment] {
        let scope = scope ?? key(target)
        return draftTarget == target.id && draftKey == scope ? draftAttachments : drafts.get(scope).attachments ?? []
    }
    func keepAttachment(_ item: DraftAttachment, target: TermTarget, scope: String? = nil) {
        let scope = scope ?? key(target)
        if draftTarget == target.id && draftKey == scope { draftAttachments.append(item) }
        else {
            var saved = drafts.get(scope); saved.attachments = (saved.attachments ?? []) + [item]
            drafts.put(saved, key: scope)
        }
    }
    func attachmentFailed(_ failure: Envelope, command: [String], target: TermTarget, scope: String? = nil) {
        let scope = scope ?? key(target)
        if draftTarget == target.id && draftKey == scope { attachmentCommand = command; attachmentFailure = failure }
        else {
            var saved = drafts.get(scope); saved.attachmentCommand = command; saved.attachmentFailure = failure
            drafts.put(saved, key: scope)
        }
    }
    func persistDraft() {
        guard !restoringDraft, let key = draftKey else { return }
        drafts.put(.init(text: draft, session: draftSession, slashSelection: composerCommands.selected,
                         slashDismissed: composerCommands.dismissed, failure: sendFailure, command: failedSendCommand, attachments: draftAttachments, attachmentFailure: attachmentFailure, attachmentCommand: attachmentCommand, inputs: inputs, boundSession: boundSession, binding: draftBinding, title: draftTitle), key: key)
    }
    func selectDraft(_ target: TermTarget, store: AirshipStore) {
        defer { readOmittedQueue(target, store: store) }
        drafts.configure(durable: !store.mock && durableDrafts)
        persistDraft()
        let unit = store.unitForDisplay(target)
        let binding = unit?.conversationBinding ?? ConversationBinding()
        let proposedKey = unit?.unit_id.map { target.host + "|unit:" + $0 } ?? target.id
        let nextKey = drafts.migrate(target.id, to: proposedKey, unitID: unit?.unit_id)
        guard draftTarget != target.id || draftKey != nextKey || draftBinding != binding else {
            draftSession = store.unitForDisplay(target)?.session_id ?? draftSession
            persistDraft(); return
        }
        persistDraft(); restoringDraft = true
        composerCommands.cancelHandoff()
        switchEdit(to: nextKey, legacy: target.id); storageKeys[target.id] = nextKey; draftKey = nextKey
        draftBinding = binding
        draftTarget = target.id
        draftTitle = target.title
        let saved = drafts.get(nextKey)
        let sameConversation = saved.binding.map { $0.sameConversation(as: binding) } ?? (binding.revision == nil || binding.revision == 0)
        boundSession = sameConversation ? saved.boundSession : nil
        draftSession = unit?.session_id ?? (sameConversation ? saved.session : nil)
        inputs = saved.inputs ?? []
        if !inFlight.contains(target.id) {
            for index in inputs.indices where inputs[index].phase == .submitting {
                inputs[index].phase = .unknown
                inputs[index].failure = .local("operation_outcome_unknown", "Message acceptance was interrupted", hint: "Inspect the host operation and queue before retrying.")
            }
        }
        draftAttachments = saved.attachments ?? []; attachmentCommand = saved.attachmentCommand ?? []
        attachmentFailure = saved.attachmentFailure
        draft = saved.text; sendFailure = saved.failure; failedSendCommand = saved.command
        failedSendTargetID = saved.failure == nil ? nil : target.id
        composerCommands.invalidate(ComposerCommands.identity(target, store: store))
        composerCommands.selected = saved.slashSelection; composerCommands.dismissed = saved.slashDismissed
        interruptFailure = nil; interruptFeedback = nil; queueFailure = nil
        restoringDraft = false
        if let queue = unit?.queue { observeRowQueue(queue, target: target) }
        persistDraft()
    }
    func savedDrafts(store: AirshipStore) -> [ConversationDrafts.Recovery] {
        drafts.configure(durable: !store.mock && durableDrafts)
        persistDraft()
        return drafts.recoverable(excluding: store.terminal?.id == draftTarget ? draftKey : nil)
    }
    func canRecoverDraft(_ entry: ConversationDrafts.Recovery? = nil, store: AirshipStore) -> Bool {
        guard let target = store.terminal, !target.isPane, !store.showsTerminal(target) else { return false }
        guard entry?.canRecover(on: target.host) != false else { return false }
        return store.canCompose(target) && store.historyHit == nil && contextSession == nil && draftTarget == target.id
            && draftBinding == (store.unitForDisplay(target)?.conversationBinding ?? ConversationBinding())
            && draft.isEmpty && draftAttachments.isEmpty
    }
    func recoverDraft(_ entry: ConversationDrafts.Recovery, store: AirshipStore) -> Bool {
        guard canRecoverDraft(entry, store: store), let scope = draftKey else { return false }
        persistDraft()
        guard drafts.recover(entry, into: scope) else { return false }
        let saved = drafts.get(scope)
        restoringDraft = true
        draft = saved.text; draftAttachments = saved.attachments ?? []
        attachmentFailure = saved.attachmentFailure; attachmentCommand = saved.attachmentCommand ?? []
        restoringDraft = false; persistDraft()
        return true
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
    private var currentSendUncertain: Bool {
        inputs.contains { $0.blocksInput(to: draftBinding) }
    }
    var failedSendCommand: [String] = []
    var dialogOutput: String?
    var failedSendTargetID: String?
    var dialog: Blocked?
    var dialogFailure: Envelope?
    private var stream: Transcript?
    let recovery = StreamRecovery()
    private var token = UUID()
    private var dialogToken = UUID()
    private var currentTarget: String?
    private var currentProjection: String?
    private var transcriptSession: String?
    private var followingIdentity: String?
    private var automaticResets = 0
    private var reads: [UUID: Task<Envelope, Never>] = [:]
    private(set) var queueSnapshots: [String: MessageQueue] = [:]; private(set) var queueReads: [String: Int] = [:]
    private func read(_ args: [String], host: String, store: AirshipStore) async -> Envelope {
        let id = UUID()
        let task = Task { await store.cli.run(args, host: host) }
        reads[id] = task
        defer { reads.removeValue(forKey: id) }
        return await withTaskCancellationHandler { await task.value } onCancel: { task.cancel() }
    }

    func reconnect(_ target: TermTarget, store: AirshipStore) {
        guard stream == nil, !loading, contextSession == nil, store.active, store.sessionSurfaceVisible,
              failure?.error?.details?["resync"]?.bool != true,
              store.terminal?.id == target.id, !store.showsTerminal(target) else { return }
        Task { await open(target, store: store, restarting: false) }
    }

    func sessionIdentity(_ target: TermTarget, store: AirshipStore) -> String {
        store.unitForDisplay(target)?.session_id
            ?? (draftTarget == target.id ? draftSession : nil) ?? ""
    }

    func close() { composerCommands.cancelHandoff(); interruptFeedback = nil; recovery.cancel(); persistDraft(); drafts.flush(); token = UUID(); dialogToken = UUID(); for task in reads.values { task.cancel() }; reads.removeAll(); stream?.stop(); stream = nil; followingIdentity = nil; loading = false; paging = false }
    func invalidateProjection() {
        close(); timeline.invalidate(retaining: contextSession == nil); transcriptSession = nil; currentProjection = nil
        find.close(); contextSession = nil; contextAnchor = nil; dialog = nil; dialogOutput = nil; dialogFailure = nil
        unavailable = nil; unavailableReason = nil; failure = nil
    }
    func open(_ target: TermTarget, store: AirshipStore, restarting: Bool = true) async {
        guard store.active, store.terminal?.id == target.id, !target.isPane, !store.showsTerminal(target) else { return }
        selectDraft(target, store: store)
        let projection = projectionIdentity(target, store: store)
        let identity = projection + "|" + String(store.termGeneration)
        let expected = sessionIdentity(target, store: store)
        let changedSession = transcriptSession.map { !expected.isEmpty && $0 != expected } == true
        if !restarting, followingIdentity == identity, stream != nil, !changedSession, store.sessionSurfaceVisible { return }
        let resetRecovery = restarting || currentProjection != projection
        if resetRecovery || changedSession { automaticResets = 0 }
        if !restarting, failure?.error?.details?["resync"]?.bool == true { return }
        close()
        if currentProjection != projection || changedSession { find.close(); contextSession = nil; contextAnchor = nil; dialog = nil; dialogOutput = nil; dialogFailure = nil }
        currentTarget = target.id; currentProjection = projection
        guard store.sessionSurfaceVisible else { return }
        contextSession = nil; contextAnchor = nil
        let active = token
        followingIdentity = identity
        loading = true; ended = false; failure = nil; unavailable = nil; unavailableReason = nil
        let tail = min(200, max(20, history.items.count))
        command = ["transcript", requestTarget(target, store: store), "--tail", String(tail)]
        if store.mock {
            let result = await read(command, host: target.host, store: store)
            guard active == token, store.terminal?.id == target.id, store.sessionSurfaceVisible else { return }
            loading = false
            if result.succeeded, let page = result.data(as: TranscriptPage.self) { apply(page, target: target, store: store) }
            else { rejectRead(result) }
            return
        }
        guard let path = store.cli.path else {
            loading = false; failure = .local("cli_missing", "airship CLI not found", hint: "Choose the CLI path in Settings."); return
        }
        let follower = Transcript(path: path, target: target, selector: requestTarget(target, store: store), loadTail: true, tail: tail) { [weak self, weak store] lines in
            guard let self, let store, active == self.token, store.sessionSurfaceVisible else { return }
            if let loss = lines.first(where: { if case .failure(let error) = $0 { return error.error?.details?["resync"]?.bool == true }; return false }) {
                self.consume([loss], target: target, store: store); return
            }
            self.consume(lines, target: target, store: store)
        }
        stream = follower; recovery.began(reset: resetRecovery); follower.start()
    }
    private func apply(_ page: TranscriptPage, target: TermTarget, store: AirshipStore) {
        guard accepts(page, target: target, store: store) else { return }
        loading = false
        recovery.receivedPage()
        unavailable = page.unavailableMessage
        unavailableReason = page.reason
        if page.reason == "runtime_unsupported" { close() }
        if page.reason == "transcript_missing", let session = page.session_id {
            let expected = sessionIdentity(target, store: store)
            if expected.isEmpty || expected == session { transcriptSession = session }
        }
        guard page.reason == nil else { return }
        transcriptSession = page.session_id
        boundSession = page.session_id ?? boundSession
        if draftTarget == target.id { draftSession = page.session_id ?? draftSession; persistDraft() }
        history.reconcile(page)
        observeInputs(target: target)
        if store.mock, let state = store.findPreview {
            find.show(history.items); find.query = state == "zero" ? "unmatched phrase" : state == "one" ? "Conversation started" : "retry"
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

    private func accepts(_ page: TranscriptPage, target: TermTarget, store: AirshipStore, requiresSession: Bool = true) -> Bool {
        let expected = contextSession ?? sessionIdentity(target, store: store)
        let sameUnit = page.unit_id == nil || draftBinding.unitID == nil || page.unit_id == draftBinding.unitID
        let sameLaunch = page.launch_id == nil || draftBinding.launchID == nil || page.launch_id == draftBinding.launchID
        let sameRevision = page.conversation_revision == nil || draftBinding.revision == nil || page.conversation_revision == draftBinding.revision
        let sameSession = page.reason != nil || expected.isEmpty || !requiresSession && page.session_id == nil || page.session_id == expected
        guard sameUnit && (contextSession != nil || sameLaunch && sameRevision) && sameSession else {
            close(); history.reset(); transcriptSession = nil
            failure = .local("conversation_changed", "Conversation identity changed", hint: "Refresh the host and reconnect to its current conversation.")
            store.refresh()
            return false
        }
        return true
    }

    private func consume(_ lines: [TranscriptLine], target: TermTarget, store: AirshipStore) {
        let active = token
        var events: [TranscriptEvent] = []
        for line in lines {
            guard active == token else { return }
            switch line {
            case .page(let page): apply(page, target: target, store: store)
            case .event(let event):
                guard accepts(TranscriptPage(session_id: event.session_id, unit_id: event.unit_id, launch_id: event.launch_id, conversation_revision: event.conversation_revision), target: target, store: store, requiresSession: false) else { return }
                events.append(event)
            case .reset(let page):
                if let page, !accepts(page, target: target, store: store, requiresSession: false) { return }
                if unavailableReason == "session_unknown", transcriptSession == nil, history.items.isEmpty,
                   let page, page.events?.isEmpty == true, page.session_id != nil,
                   page.unit_id != nil, page.unit_id == draftBinding.unitID,
                   page.launch_id != nil, page.launch_id == draftBinding.launchID,
                   page.conversation_revision == draftBinding.revision {
                    apply(page, target: target, store: store)
                    continue
                }
                if let previous = transcriptSession, let replacement = page?.session_id,
                   replacement != previous, replacement == sessionIdentity(target, store: store) { automaticResets = 0 }
                guard automaticResets < 1 || Date().timeIntervalSince(history.refetched) > ChatHistory.resetWindow else {
                    command = ["transcript", requestTarget(target, store: store), "--tail", "200"]
                    loseHistory(TranscriptParser.lostRecord(message: "Conversation history repeatedly requested a reload"))
                    return
                }
                automaticResets += 1; history.refetched = Date()
                close()
                transcriptSession = nil
                let reset = token
                Task { if reset == token { await open(target, store: store, restarting: false) } }
                return
            case .failure(let error):
                command = ["transcript", requestTarget(target, store: store), "--tail", "200"] + (loading ? [] : ["--follow"])
                if error.error?.details?["resync"]?.bool == true {
                    loseHistory(error)
                    return
                }
                loading = false; failure = error
            case .ended:
                loading = false
                ended = true; stream = nil; recoverStream(target, store: store)
            }
        }
        guard active == token else { return }
        if !events.isEmpty, ["session_unknown", "transcript_missing"].contains(unavailableReason ?? "") {
            unavailable = nil; unavailableReason = nil
            boundSession = transcriptSession ?? boundSession
        }
        history.apply(events); observeInputs(target: target); refreshAnchor(target, store: store)
    }
    private func loseHistory(_ error: Envelope) {
        close(); history.reset(); transcriptSession = nil; find.close()
        unavailable = nil; unavailableReason = nil; ended = true; failure = error
    }
    private func rejectRead(_ result: Envelope) {
        if result.succeeded {
            loseHistory(TranscriptParser.lostRecord(message: "Conversation response could not be decoded"))
        } else { loading = false; failure = result }
    }
    func showHit(_ hit: HistoryHit, target: TermTarget, store: AirshipStore) async {
        close(); history.reset(); currentTarget = target.id; loading = true; failure = nil; ended = false
        contextSession = hit.session_id; contextAnchor = hit.event_id
        let active = token
        command = ["transcript", hit.unit, "--session", hit.session_id] + (hit.event_id.isEmpty ? [] : ["--around", hit.event_id]) + ["--tail", "40"]
        let result = await read(command, host: hit.host, store: store)
        guard active == token, store.terminal?.id == target.id else { return }
        loading = false
        if result.succeeded, let page = result.data(as: TranscriptPage.self) {
            history.replace(page); history.browse(); find.update(history.items)
            find.selected = find.matches.firstIndex { $0.event == hit.event_id } ?? 0; find.revision += 1
        } else { rejectRead(result) }
    }
    func latest(_ target: TermTarget, store: AirshipStore) async {
        if contextSession != nil || history.needsLatest { store.historyHit = nil; history.resume(); await open(target, store: store); return }
        history.follow(); observeInputs(target: target)
    }
    func earlier(_ target: TermTarget, store: AirshipStore) async {
        guard !paging, history.canPage, store.sessionSurfaceVisible else { return }
        paging = true; history.browse(); let active = token
        let args = ["transcript", requestTarget(target, store: store), "--tail", "100"] + history.earlierArguments + ((contextSession ?? transcriptSession).map { ["--session", $0] } ?? [])
        let result = await read(args, host: target.host, store: store)
        guard active == token else { return }
        paging = false
        if result.succeeded, let page = result.data(as: TranscriptPage.self) {
            guard accepts(page, target: target, store: store) else { return }
            history.prepend(page); failure = nil
        } else { rejectRead(result); command = args }
    }
    func full(_ event: TranscriptEvent, target: TermTarget, store: AirshipStore) async {
        let active = token, args = ["transcript", requestTarget(target, store: store), "--full", event.id] + ((contextSession ?? transcriptSession).map { ["--session", $0] } ?? [])
        let result = await read(args, host: target.host, store: store)
        guard active == token else { return }
        if result.succeeded {
            if result.data?["events"] == nil, let event = result.data(as: TranscriptEvent.self) {
                guard accepts(TranscriptPage(session_id: event.session_id, unit_id: event.unit_id, launch_id: event.launch_id, conversation_revision: event.conversation_revision), target: target, store: store, requiresSession: false) else { return }
                failure = nil; history.apply([event])
            }
            else if result.data?["events"] != nil, let page = result.data(as: TranscriptPage.self) {
                guard accepts(page, target: target, store: store) else { return }
                failure = nil; history.apply(page.events ?? [])
            } else { rejectRead(result); command = args }
        }
        else { failure = result; command = args }
    }
    var showsDialog: Bool { dialog != nil || dialogOutput != nil || dialogFailure != nil }
    func clearDialog() { dialogToken = UUID(); dialog = nil; dialogOutput = nil; dialogFailure = nil }
    func readDialog(_ target: TermTarget, blocked: Blocked?, store: AirshipStore) async {
        guard store.terminal?.id == target.id, !target.isPane, !store.showsTerminal(target) else { return }
        guard let blocked, store.sessionSurfaceVisible else { clearDialog(); return }
        guard store.unit(target.host, target.target)?.blocked?.fingerprint == blocked.fingerprint else { return }
        dialogToken = UUID(); let reading = dialogToken
        if dialog?.fingerprint != blocked.fingerprint { dialog = blocked; dialogOutput = nil }
        dialogFailure = nil
        guard blocked.kind != "input_held" else { return }
        let result = await read(["dialog", requestTarget(target, store: store)], host: target.host, store: store)
        guard reading == dialogToken, store.terminal?.id == target.id, store.sessionSurfaceVisible else { return }
        if result.succeeded {
            dialog = result.data?["blocked"]?.decode(Blocked.self)
            dialogOutput = result.data?["screen_tail"]?.string
        } else { dialogFailure = result }
    }
    func keepFirstDraft(_ text: String, target: TermTarget, store: AirshipStore, unit: Unit? = nil) {
        drafts.configure(durable: !store.mock && durableDrafts)
        let scope = unit?.unit_id.map { target.host + "|unit:" + $0 } ?? key(target)
        var saved = drafts.get(scope)
        if saved.text.isEmpty && (saved.attachments ?? []).isEmpty { saved.text = text }
        saved.title = target.title
        drafts.put(saved, key: scope)
        if store.terminal?.id == target.id, unit == nil || unit?.unit_id == store.unitForDisplay(target)?.unit_id { selectDraft(target, store: store); draft = saved.text }
    }

    func sendFirst(_ target: TermTarget, text: String, store: AirshipStore, unit: Unit? = nil) async {
        let owner = unit ?? store.unitForDisplay(target)
        let scope = owner?.unit_id.map { target.host + "|unit:" + $0 } ?? key(target)
        let binding = owner?.conversationBinding ?? ConversationBinding()
        guard !store.mock, store.active, !inFlight.contains(target.id), !(drafts.get(scope).inputs ?? []).contains(where: { $0.blocksInput(to: binding) }) else { return }
        let fence = owner?.conversationBinding.sendArguments ?? []
        let args = ["send", owner?.unit_id ?? target.target, "--text", text, "--queue"] + fence
        let input = beginInput(target, text: text, attachments: [], command: args, store: store, unit: owner)
        await submit(input, target: target, store: store)
    }

    func beginMessage(_ target: TermTarget, text: String, unit: Unit, store: AirshipStore, queue: MessageQueue? = nil) -> ConversationInput? {
        drafts.configure(durable: !store.mock && durableDrafts)
        persistDraft()
        let scope = unit.unit_id.map { target.host + "|unit:" + $0 } ?? target.id
        let latest = store.unit(target.host, target.target)
        guard store.canMutate(target.host), !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              latest == nil || latest?.conversationBinding == unit.conversationBinding,
              !inFlight.contains(target.id), !(drafts.get(scope).inputs ?? []).contains(where: { $0.blocksInput(to: unit.conversationBinding) }),
              queue != nil || !(latest ?? unit).queueOmitted,
              !((queue ?? latest?.queue ?? unit.queue)?.messages ?? []).contains(where: unit.conversationBinding.blocksInput),
              (latest ?? unit).isTypeable, !(latest ?? unit).isMoving else { return nil }
        let args = ["send", unit.unit_id ?? target.target, "--text", text, "--queue"] + unit.conversationBinding.sendArguments
        return beginInput(target, text: text, attachments: [], command: args, store: store, unit: unit, consumesDraft: false, sourceScope: messageDraftScope(target, unit: unit))
    }

    func completeMessage(_ input: ConversationInput, target: TermTarget, store: AirshipStore) async -> ConversationInput {
        await submit(input, target: target, store: store)
    }

    private func messageDraftScope(_ target: TermTarget, unit: Unit) -> String {
        (unit.unit_id.map { target.host + "|unit:" + $0 } ?? target.id) + "|message"
    }

    func messageDraft(_ target: TermTarget, unit: Unit, store: AirshipStore) -> String {
        drafts.configure(durable: !store.mock && durableDrafts)
        return drafts.get(messageDraftScope(target, unit: unit)).text
    }

    func saveMessageDraft(_ text: String, target: TermTarget, unit: Unit, store: AirshipStore, replacing previous: String? = nil) {
        drafts.configure(durable: !store.mock && durableDrafts)
        let scope = messageDraftScope(target, unit: unit)
        if let previous, drafts.get(scope).text != previous { return }
        drafts.put(.init(text: text, binding: unit.conversationBinding, title: "Message to " + target.title), key: scope)
    }

    func storedInput(_ input: ConversationInput) -> ConversationInput {
        input.draftKey.flatMap { drafts.get($0).inputs?.first(where: { $0.id == input.id }) } ?? input
    }

    func unresolvedMessage(_ target: TermTarget, unit: Unit, store: AirshipStore) -> ConversationInput? {
        drafts.configure(durable: !store.mock && durableDrafts)
        persistDraft()
        let scope = unit.unit_id.map { target.host + "|unit:" + $0 } ?? target.id
        let inputs = drafts.get(scope).inputs ?? []
        return inputs.last { $0.fenced && !$0.binding.isEarlierConversation(than: unit.conversationBinding) } ?? inputs.last(where: \.fenced)
    }

    func canSubmit(_ target: TermTarget, store: AirshipStore) -> Bool {
        store.canCompose(target) && store.canSend(target) && !currentSendUncertain && store.historyHit == nil
            && !queueUnread(target, store: store) && !(queue(store.unitForDisplay(target)).messages ?? []).contains(where: draftBinding.blocksInput)
            && contextSession == nil && draftTarget == target.id && !sending
            && draftBinding == (store.unitForDisplay(target)?.conversationBinding ?? ConversationBinding())
            && store.sessionSurfaceVisible && store.terminal?.id == target.id
            && (!draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !draftAttachments.isEmpty)
            && (!draft.hasPrefix("/") || composerCommands.isReady(for: ComposerCommands.identity(target, store: store)))
            && ComposerMatch.command(draft, in: composerCommands.rows)?.behavior != "unsupported"
    }

    func send(_ target: TermTarget, store: AirshipStore) {
        guard canSubmit(target, store: store) else { return }
        let command = ComposerMatch.command(draft, in: composerCommands.rows)
        let args = ["send", draftBinding.unitID ?? target.target, "--text", ComposerMatch.nativeText(draft, command: command)] + draftBinding.sendArguments
            + draftAttachments.flatMap(\.arguments) + (command?.behavior == "terminal" ? ["--draft"] : ["--queue"])
        let input = beginInput(target, text: draft, attachments: draftAttachments, command: args, store: store, draftPlacement: command?.behavior == "terminal")
        if input.placesDraft {
            composerCommands.awaitPlacement(input, store: store)
        }
        Task { await submit(input, target: target, store: store) }
    }

    private func beginInput(_ target: TermTarget, text: String, attachments: [DraftAttachment], command: [String], store: AirshipStore, unit: Unit? = nil, consumesDraft: Bool = true, sourceScope: String? = nil, draftPlacement: Bool = false) -> ConversationInput {
        let owner = unit ?? store.unitForDisplay(target)
        let binding = unit?.conversationBinding ?? draftBinding
        let scope = unit.map { owner in owner.unit_id.map { target.host + "|unit:" + $0 } ?? target.id } ?? key(target)
        var saved = drafts.get(scope)
        saved.title = target.title
        var input = ConversationInput(text: text, attachments: attachments, command: command, session: owner?.session_id, draftPlacement: draftPlacement, unitID: binding.unitID, launchID: binding.launchID, conversationRevision: binding.revision, draftKey: scope)
        if !consumesDraft { input.restoresDraft = false }
        if saved.binding == nil { saved.binding = binding }
        if let prior = saved.inputs?.last, prior.phase == .notAttempted, prior.operationID == nil, prior.messageID == nil,
           prior.text == text, prior.attachments == attachments, prior.command == command, prior.restoresDraft == input.restoresDraft {
            input.id = prior.id
            saved.inputs?.removeLast()
        }
        if draftTarget == target.id { interruptFeedback = nil }
        inFlight.insert(target.id)
        saved.inputs = (saved.inputs ?? []) + [input]
        if consumesDraft && saved.text == text && (saved.attachments ?? []) == attachments { saved.text = ""; saved.attachments = [] }
        saved.failure = nil; saved.command = []
        drafts.put(saved, key: scope, consumingTextFrom: sourceScope, matchingText: text)
        drafts.flush()
        if draftTarget == target.id, draftKey == scope {
            restoringDraft = true
            inputs = saved.inputs ?? []
            if consumesDraft && draft == text && draftAttachments == attachments { draft = ""; draftAttachments = [] }
            sendFailure = nil; failedSendCommand = []; failedSendTargetID = nil
            restoringDraft = false; persistDraft()
        }
        return input
    }

    @discardableResult private func submit(_ input: ConversationInput, target: TermTarget, store: AirshipStore) async -> ConversationInput {
        let scoped = input.attachments.map { URL(fileURLWithPath: $0.path) }.filter { $0.startAccessingSecurityScopedResource() }
        defer { scoped.forEach { $0.stopAccessingSecurityScopedResource() } }
        let (result, submittedCommand) = await submitAttachments(input, target: target, store: store)
        inFlight.remove(target.id)
        var completed = drafts.get(input.draftKey ?? key(target)).inputs?.first(where: { $0.id == input.id }) ?? input
        completed.complete(result)
        if let snapshot = queueSnapshots[input.draftKey ?? key(target)],
           let message = snapshot.messages?.first(where: { completed.matches($0) }) { completed.observe(message, revision: snapshot.revision) }
        finishInput(completed, target: target, failureCommand: submittedCommand)
        if completed.phase == .notAttempted, completed.restoresDraft != false, !completed.placesDraft,
           completed.failure?.code == "not_ready", draftTarget == target.id, draftKey == completed.draftKey {
            let failed = completed
            store.setToast(Toast(message: result.sentence("Message was not sent"), hint: result.error?.hint,
                                 command: "airship " + Shell.join(CLIArgs.full(submittedCommand, host: target.host)), error: true, retry: { [weak self, weak store] in
                guard let self, let store, let current = inputs.last,
                      current.id == failed.id, current.phase == .notAttempted,
                      current.operationID == nil, current.messageID == nil,
                      draftKey == failed.draftKey, draftBinding == failed.binding,
                      draft == failed.text, draftAttachments == failed.attachments, canSubmit(target, store: store) else { return }
                store.toast = nil
                let retry = beginInput(target, text: failed.text, attachments: failed.attachments, command: failed.command, store: store)
                Task { await self.submit(retry, target: target, store: store) }
            }, retryLabel: "Send when ready"))
        }
        store.refresh(); if store.terminal?.id == target.id { readOmittedQueue(target, store: store) }
        return completed
    }

    private func finishInput(_ input: ConversationInput, target: TermTarget, failureCommand: [String]? = nil) {
        let scope = input.draftKey ?? key(target)
        var saved = drafts.get(scope)
        var values = saved.inputs ?? []
        if let index = values.firstIndex(where: { $0.id == input.id }) { values[index] = input }
        else { values.append(input) }
        saved.inputs = values
        let latest = values.last
        saved.failure = latest?.failure
        saved.command = latest?.failure == nil ? [] : (latest?.id == input.id ? failureCommand : nil) ?? latest?.command ?? []
        if input.restoresDraft != false && input.phase == .notAttempted && saved.text.isEmpty && (saved.attachments ?? []).isEmpty && latest?.id == input.id && input.binding.sameConversation(as: saved.binding ?? ConversationBinding()) {
            saved.text = input.text; saved.attachments = input.attachments
        }
        drafts.put(saved, key: scope)
        guard draftTarget == target.id, draftKey == scope else { return }
        restoringDraft = true
        inputs = values; draft = saved.text; draftAttachments = saved.attachments ?? []
        failedSendCommand = saved.command; failedSendTargetID = input.failure == nil ? nil : target.id
        sendFailure = saved.failure
        if input.failure == nil { attachmentFailure = nil; attachmentCommand = [] }
        restoringDraft = false; persistDraft()
        observeInputs(target: target)
    }

    func inspectInput(_ input: ConversationInput, target: TermTarget, store: AirshipStore) async {
        guard !inspecting else { return }
        let reading = token
        inspecting = true
        defer { inspecting = false }
        let scope = input.draftKey ?? key(target)
        var updated = input
        if let operation = input.inspectionOperationID {
            let result = await read(["operation", "show", operation], host: target.host, store: store)
            guard store.active, reading == token, !Task.isCancelled else { return }
            updated = drafts.get(scope).inputs?.first(where: { $0.id == input.id }) ?? updated
            if result.succeeded, let record = result.data?["operation"], record["id"]?.string == operation {
                if record["phase"]?.string == "succeeded", let data = record["result"] { updated.complete(.success(data)) }
                else if record["phase"]?.string == "cancelled", record["outcome"]?.string == "confirmed", let data = record["result"], data["result"]?.string == "cancelled", updated.messageID == nil || data["message_id"]?.string == updated.messageID { updated.complete(.success(data)) }
            } else if draftTarget == target.id, draftKey == scope { queueFailure = result; queueCommand = ["operation", "show", operation] }
        }
        guard let selector = inspectionQueueSelector(for: input, target: target, store: store) else {
            if !updated.fenced { updated.failure = nil }
            finishInput(updated, target: target)
            return
        }
        let args = ["queue", "ls", selector]
        let result = await read(args, host: target.host, store: store)
        guard store.active, reading == token, !Task.isCancelled else { return }
        if result.succeeded, let queue = result.data(as: MessageQueue.self), queue.belongs(to: target.target) {
            if let latest = drafts.get(scope).inputs?.first(where: { $0.id == input.id }), latest.phase == .delivered || latest.settled || (latest.queueRevision ?? 0) > (updated.queueRevision ?? 0) { updated = latest }
            if let message = queue.messages?.first(where: { updated.matches($0) }) { updated.observe(message, revision: queue.revision, authoritative: true) }
            retainQueue(queue, target: target, scope: scope)
        } else if draftTarget == target.id, draftKey == scope { queueFailure = result.queueReadFailure; queueCommand = args }
        if !updated.fenced { updated.failure = nil }
        finishInput(updated, target: target)
    }

    func inspectQueue(_ target: TermTarget, store: AirshipStore) async {
        let active = token
        let result = await read(["queue", "ls", requestTarget(target, store: store)], host: target.host, store: store)
        guard active == token, draftTarget == target.id else { return }
        if result.succeeded, let queue = result.data(as: MessageQueue.self), queue.belongs(to: target.target) {
            queueFailure = nil; observeQueue(queue, target: target)
        } else { queueFailure = result.queueReadFailure; queueCommand = ["queue", "ls", requestTarget(target, store: store)] }
    }

    func observeQueue(_ snapshot: MessageQueue, target: TermTarget) {
        retainQueue(snapshot, target: target, scope: key(target))
    }
    func retainQueue(_ snapshot: MessageQueue, target: TermTarget, scope: String, complete: Bool = true) {
        guard snapshot.belongs(to: target.target), (snapshot.revision ?? 0) >= (queueSnapshots[scope]?.revision ?? 0) else { return }
        if queueSnapshots[scope] == nil, queueSnapshots.count >= 128 {
            queueSnapshots = queueSnapshots.filter { $0.key == draftKey }; queueReads = queueReads.filter { $0.key == draftKey }
        }
        if scope == cachedQueueProjection?.key.scope, snapshot != queueSnapshots[scope] { cachedQueueProjection = nil }
        queueSnapshots[scope] = snapshot; if complete { queueReads[scope] = snapshot.revision ?? 0 }
        var saved = drafts.get(scope)
        for index in (saved.inputs ?? []).indices {
            if let message = snapshot.messages?.first(where: { saved.inputs?[index].matches($0) == true }) { saved.inputs?[index].observe(message, revision: snapshot.revision) }
        }
        if saved.inputs?.last?.failure == nil && !(saved.inputs ?? []).contains(where: \.fenced) { saved.failure = nil }
        drafts.put(saved, key: scope)
        guard contextSession == nil, draftTarget == target.id, draftKey == scope else { return }
        if inputs != saved.inputs ?? [] { inputs = saved.inputs ?? [] }
        if inputs.last?.failure == nil && !inputs.contains(where: \.fenced) { sendFailure = nil }
        observeInputs(target: target)
    }
    func observeInputs(target: TermTarget) {
        guard currentTarget == target.id, draftTarget == target.id, contextSession == nil else { return }
        let snapshot = queue(nil), complete = queueComplete
        inputs.removeAll { input in
            complete && input.phase == .queued && input.queueRevision.map { (snapshot.revision ?? -1) >= $0 } == true && !(snapshot.messages ?? []).contains(where: input.matches)
        }
        for index in inputs.indices where inputs[index].phase == .delivered && !inputs[index].isControlled && !inputs[index].placesDraft && inputs[index].transcriptEvent == nil {
            guard inputs[index].binding.sameConversation(as: draftBinding) else { continue }
            guard let session = transcriptSession, let nativeEvent = inputs[index].nativeEventID, inputs[index].session == session else { continue }
            if let event = history.items.first(where: { $0.event.kind == "user" && $0.id == nativeEvent }) {
                inputs[index].transcriptEvent = event.id; inputs[index].session = session
            }
        }
        composerCommands.checkTerminalHandoff(target, inputs: inputs, draftBinding: draftBinding, draftKey: draftKey)
        if inputs.count > 100 { inputs = ConversationInput.retained(inputs) }
    }
    func inputLabel(_ input: ConversationInput) -> String {
        input.binding.sameConversation(as: draftBinding) ? input.label : input.label + " · Previous conversation"
    }
    func isCurrentConversation(_ message: QueuedMessage) -> Bool {
        message.conversation_revision == draftBinding.revision
    }
    func queue(_ unit: Unit?) -> MessageQueue {
        queueSnapshot(unit) ?? MessageQueue()
    }
    private func queueSnapshot(_ unit: Unit?) -> MessageQueue? {
        guard let draftKey, let snapshot = queueSnapshots[draftKey] else { return nil }
        if let unit {
            guard unit.unit_id == draftBinding.unitID, snapshot.belongs(to: unit.displayName) else { return nil }
        }
        return snapshot
    }
    func queueProjection(_ unit: Unit?) -> QueueProjection {
        let snapshot = queueSnapshot(unit), inputs = self.inputs
        let key = QueueProjection.Key(scope: snapshot == nil ? nil : draftKey, revision: snapshot?.revision,
                                      conversation: draftBinding.revision, session: unit?.session_id, editing: editingMessage != nil)
        if let cachedQueueProjection, cachedQueueProjection.key == key { return cachedQueueProjection.value }
        let projection = QueueProjection(snapshot: snapshot ?? MessageQueue(), inputs: inputs, key: key)
        cachedQueueProjection = (key, projection)
        return projection
    }
    func changeQueue(_ action: String, message: QueuedMessage? = nil, order: [String] = [], originalOrder: [String] = [], revision: Int? = nil, target: TermTarget, store: AirshipStore) {
        guard store.terminal?.id == target.id, draftTarget == target.id,
              store.unitForDisplay(target)?.conversationBinding == draftBinding,
              store.canCompose(target), !queueBusy else { return }
        if action == "edit", let message, !isCurrentConversation(message) { return }
        let scope = key(target), selector = requestTarget(target, store: store), owner = draftBinding
        var change = QueueChange(action: action, selector: selector, message: message, order: order, originalOrder: originalOrder, text: queueEditText, revision: revision ?? queue(nil).revision ?? 0)
        queueBusy = true; queueFailure = nil; queueCommand = change.arguments
        Task {
            var result = await store.cli.run(change.arguments, host: target.host)
            var settled = result.succeeded, conflict = false, latest: MessageQueue?
            if !settled {
                let fresh = await store.cli.run(["queue", "ls", selector], host: target.host)
                if fresh.succeeded, let queue = fresh.data(as: MessageQueue.self), queue.belongs(to: target.target) { latest = queue }
                if let latest { retainQueue(latest, target: target, scope: scope) }
                let binding = store.unitForDisplay(target)?.conversationBinding ?? owner
                switch latest.map({ change.retry(after: result, on: $0, current: { $0.conversation_revision == binding.revision }) }) {
                case .done: settled = true
                case .refused(let refusal): result = refusal
                case .conflict(let refusal): result = refusal; conflict = true
                case .again(let next): change = next; result = await store.cli.run(next.arguments, host: target.host); settled = result.succeeded
                case nil: break
                }
            }
            store.refresh(); queueBusy = false
            let shown = store.terminal?.id == target.id && draftTarget == target.id && draftKey == scope
            guard settled else {
                rebaseEdit(of: message, onto: latest, scope: scope, conflictShown: conflict && shown)
                if shown { queueFailure = result; queueCommand = change.arguments } else { change.reportAway(result, target: target, store: store) }; return
            }
            if action == "cancel", let message {
                var saved = drafts.get(scope)
                for index in (saved.inputs ?? []).indices where saved.inputs?[index].matches(message) == true { saved.inputs?[index].phase = .cancelled; saved.inputs?[index].failure = nil }
                drafts.put(saved, key: scope)
            }
            if let snapshot = result.data(as: MessageQueue.self) ?? latest { retainQueue(snapshot, target: target, scope: scope) }
            closeEdit(of: message, scope: scope); if shown { queueFailure = nil }
        }
    }
}
