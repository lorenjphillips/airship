import SwiftUI
import AppKit
struct SessionWorkspace: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    private var terminalMode: Bool { store.showsTerminal(term) }
    private var unit: Unit? { store.unitForDisplay(term) }
    private var dialogBlocked: Blocked? { unit?.blocked.flatMap { $0.kind == "limit" ? nil : $0 } }
    var body: some View {
        Group {
            if terminalMode { TerminalPane(term: term) }
            else if let unit, store.historyHit == nil, unit.isCommand || unit.isFinished && unit.isProgrammatic {
                LaneDetail(term: term, unit: unit)
            } else { ChatPane(term: term, chat: store.chat) }
        }
        .modifier(FileDropTarget(target: term))
        .task(id: "\(store.chat.projectionIdentity(term, store: store))|\(terminalMode)|\(store.sessionSurfaceVisible)|\(store.termGeneration)|\(store.historyHit?.id ?? "")|\(unit?.isCommand == true)|\(store.chat.sessionIdentity(term, store: store))") {
            guard !Task.isCancelled, store.terminal?.id == term.id else { return }
            guard store.sessionSurfaceVisible, !terminalMode else { store.chat.close(); return }
            if let hit = store.historyHit, hit.host == term.host, hit.unit == term.target, !terminalMode {
                await store.chat.showHit(hit, target: term, store: store)
                return
            }
            guard !Task.isCancelled, store.terminal?.id == term.id, !terminalMode, store.sessionSurfaceVisible else { return }
            guard unit?.isCommand != true else { store.chat.close(); return }
            await store.chat.open(term, store: store, restarting: false)
            await store.chat.readDialog(term, blocked: dialogBlocked, store: store)
        }
        .task(id: dialogBlocked?.fingerprint) {
            guard !terminalMode, store.historyHit == nil else { return }
            await store.chat.readDialog(term, blocked: dialogBlocked, store: store)
        }
        .onDisappear { if store.terminal?.id == term.id { store.chat.close() } }
    }
}

struct ChatPane: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    @Bindable var chat: ChatSession
    @State private var atBottom = true
    @State private var userScrolling = false
    @State private var pinTop = false
    @State private var position = ScrollPosition(edge: .bottom)
    @State private var composerFocused = false
    @State private var slashHeight: CGFloat = 0
    private var commands: ComposerCommands { chat.composerCommands }
    private var commandIdentity: String { ComposerCommands.identity(term, store: store) }
    private var slashQuery: String? { ComposerMatch.query(chat.draft) }
    private var slashRequested: Bool { chat.draft.hasPrefix("/") }
    private var slashOpen: Bool { slashQuery != nil && commands.dismissed != chat.draft && (composerFocused || store.commandPreview != nil) }
    private var slashMatches: [ComposerCommand] { ComposerMatch.filter(commands.rows, slashQuery ?? "") }
    private var commandHint: String {
        guard let row = ComposerMatch.command(chat.draft, in: commands.rows), chat.draft == "/" + row.name + " " else { return "" }
        return row.argument_hint
    }
    private var proposals: [(String, Decision)] { store.decisions.filter { ($0.1.action?.kind == "host.add" || $0.1.isDeliveryUnknown) && $0.1.asker?.unit == term.target && $0.0 == term.host } }
    private var unit: Unit? { store.unitForDisplay(term) }
    private var liveUnit: Bool { store.unit(term.host, term.target) != nil }
    private var activity: String? { store.activityForDisplay(term.host, term.target)?.value ?? unit?.activity }

    var body: some View {
        GeometryReader { geometry in
            let transcriptFloor = min(Space.scaled(120), geometry.size.height * 0.25)
            let prompt = promptHeight(geometry.size.height)
            VStack(spacing: 0) {
                if chat.find.open { ConversationFindBar(term: term, find: chat.find) }
                if chat.contextSession != nil {
                    HStack {
                        Text("Earlier conversation · read only").textStyle(.caption).foregroundStyle(P.text3)
                        Spacer()
                        AButton(liveUnit ? "Return to latest" : "Close history", kind: .quiet, size: .sm) {
                            if liveUnit { Task { await chat.latest(term, store: store) } } else { store.closeTerminal() }
                        }
                    }.padding(.horizontal, Space.x24).padding(.vertical, Space.x4)
                    if let failure = chat.failure {
                        ErrorBlock(message: failure.error?.message ?? "Could not load this history match", hint: failure.error?.hint ?? "Search again to refresh this anchor.", command: "airship " + Shell.join(CLIArgs.full(chat.command, host: term.host)), retry: {
                            if let hit = store.historyHit { Task { await chat.showHit(hit, target: term, store: store) } }
                        }).padding(.horizontal, Space.x24)
                    }
                    if let hit = store.historyHit, !chat.history.items.contains(where: { $0.id == hit.event_id && !FindText.ranges(FindText.content($0.event), chat.find.query).isEmpty }) {
                        Text(FindText.snippet(hit, query: chat.find.query)).textStyle(.small).foregroundStyle(P.text2)
                            .lineLimit(3).frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, Space.x24).padding(.vertical, Space.x4)
                    }
                }
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 0) {
                        if chat.history.before != nil {
                            AButton(chat.paging ? "Loading earlier…" : "Earlier messages", kind: .quiet, size: .sm, help: Shortcuts.help("Earlier history", .chatEarlier)) { page() }
                                .frame(maxWidth: .infinity)
                        }
                        if chat.loading && chat.history.items.isEmpty {
                            ChatWaiting(title: term.title).id(term.id)
                        } else if store.canCompose(term) && chat.inputs.isEmpty && chat.history.items.isEmpty && chat.failure == nil && chat.unavailable == nil {
                            VStack(alignment: .leading, spacing: 8) {
                                Text("What shall we work on?").font(.appSystem(size: 22, weight: .medium)).foregroundStyle(P.text)
                                Text("Send a message to get started.").textStyle(.body).foregroundStyle(P.text3)
                            }.frame(maxWidth: .infinity, minHeight: 200, alignment: .center).padding(.top, 32)
                        }
                        let gaps = ChatRhythm.gaps(chat.history.items)
                        let expanded = chat.history.expanded
                        let previewExpanded = store.chatPreviewExpanded
                        let findQuery = chat.find.open ? chat.find.query : ""
                        let currentMatch = chat.find.open ? chat.find.current : nil
                        ForEach(chat.history.items) { item in
                            ChatEventRow(item: item, expanded: expanded.contains(item.id) != (previewExpanded && item.event.tool?.category == "edit"), findQuery: findQuery, currentMatch: currentMatch?.event == item.id ? currentMatch?.range : nil, onToggle: { toggle(item.id) }) {
                                Task { await chat.full(item.event, target: term, store: store) }
                            }.equatable().padding(.bottom, gaps[item.id] ?? Space.scaled(18)).id(item.id)
                        }
                        if let notice = chat.interruptNotice {
                            ChatEventRow(item: ChatItem(TranscriptEvent(id: "interrupt-notice", kind: "notice", text: notice))).padding(.bottom, 12).id("interrupt-notice")
                        }
                        ForEach(chat.visibleInputs(unit)) { input in
                            VStack(alignment: .trailing, spacing: 6) {
                                PendingInputRow(text: input.queuedText ?? input.text, attachments: input.attachments.map(\.name), label: chat.inputLabel(input))
                                if input.fenced && input.phase != .submitting {
                                    AButton("Check delivery", kind: .quiet, size: .sm, loading: chat.inspecting) {
                                        Task { await chat.inspectInput(input, target: term, store: store) }
                                    }.disabled(chat.inspecting)
                                }
                            }.padding(.bottom, Space.x16)
                        }
                    }
                    .scrollTargetLayout()
                    .frame(maxWidth: 720, alignment: .leading)
                    .padding(.horizontal, 28).padding(.top, 28).padding(.bottom, 12)
                    .frame(maxWidth: .infinity)
                }
                .compositingGroup().clipped()
                .padding(.top, 1)
                .scrollPosition($position)
                .onScrollTargetVisibilityChange(idType: String.self, threshold: 0.01) { ids in
                    if chat.history.browsing { chat.history.scrollAnchor = ids.first }
                }
                .onAppear { restorePosition() }
                .onChange(of: ObjectIdentifier(chat.history)) { _, _ in restorePosition() }
                .defaultScrollAnchor(.bottom, for: .initialOffset)
                .defaultScrollAnchor(pinTop ? .top : .bottom, for: .sizeChanges)
                .onScrollPhaseChange { _, phase in
                    userScrolling = phase == .interacting || phase == .tracking || phase == .decelerating
                    if phase == .idle && atBottom && chat.contextSession == nil { chat.history.follow() }
                }
                .onScrollGeometryChange(for: ChatScrollGeometry.self) { geometry in
                    ChatScrollGeometry(offset: geometry.contentOffset.y, bottom: geometry.contentSize.height - geometry.visibleRect.maxY < 48, top: geometry.visibleRect.minY < 50, outside: geometry.contentSize.height > 0 && geometry.visibleRect.minY >= geometry.contentSize.height)
                } action: { old, new in
                    atBottom = new.bottom
                    if new.outside, let last = chat.history.items.last { position.scrollTo(id: last.id, anchor: .bottom) }
                    if userScrolling && new.offset < old.offset - 2 && !new.bottom { chat.history.browse() }
                    if userScrolling && new.top && !old.top && chat.history.browsing { page() }
                }
                .background {
                    ChatRevisionObserver(history: chat.history) {
                        chat.observeQueue(chat.queue(unit), target: term)
                        chat.find.update(chat.history.items)
                        if let anchor = chat.contextAnchor {
                            chat.contextAnchor = nil
                            position.scrollTo(id: anchor, anchor: .top)
                        } else if store.mock, let anchor = store.chatPreviewAnchor {
                            chat.history.browse()
                            position.scrollTo(id: anchor, anchor: .top)
                        }
                    }
                }
                .onChange(of: chat.find.revision) { _, _ in
                    if let match = chat.find.current {
                        chat.history.browse()
                        position.scrollTo(id: match.event, anchor: .top)
                    }
                }
                .onReceive(NotificationCenter.default.publisher(for: .airshipChatAction)) { note in
                    guard let id = note.object as? ShortcutID else { return }
                    if id == .chatEarlier { page() }
                    if id == .chatLatest { latest() }
                    if id == .toolToggle, let selected = chat.selectedToolID { toggle(selected) }
                }
                .overlay(alignment: .bottom) {
                    if chat.history.browsing && chat.contextSession == nil {
                        AButton("Jump to latest" + (chat.history.pending > 0 ? " · \(chat.history.pending)" : ""), kind: .secondary, size: .sm, help: Shortcuts.help("Jump to latest", .chatLatest)) { latest() }
                            .padding(.bottom, 8)
                    }
                }
                .safeAreaInset(edge: .bottom, spacing: 0) {
                    if chat.contextSession == nil && !store.canCompose(term) { readOnlyFooter.background(P.canvas) }
                    if chat.contextSession == nil && store.canCompose(term) { dock(prompt: prompt, noticeLimit: max(100, geometry.size.height - prompt - 110 - transcriptFloor - (working ? 36 : 0)), popupLimit: max(80, min(300, geometry.size.height - prompt - 120)))
                        .background(P.canvas) }
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .background(P.canvas)
        .clipped()
        .accessibilityLabel("Conversation with \(term.title)")
        .task(id: commandIdentity + "|\(slashRequested)|\(store.canCompose(term))") {
            commands.invalidate(commandIdentity)
            if store.canCompose(term) && slashRequested { await commands.load(term, identity: commandIdentity, store: store) }
        }
        .onChange(of: unit?.session_id) { _, _ in chat.selectDraft(term, store: store) }
        .onChange(of: commands.selected) { _, _ in chat.persistDraft() }
        .onChange(of: commands.dismissed) { _, _ in chat.persistDraft() }
    }
    private func restorePosition() {
        if chat.history.browsing, let anchor = chat.history.scrollAnchor {
            position.scrollTo(id: anchor, anchor: .top)
        } else { position.scrollTo(edge: .bottom) }
    }
    private func latest() {
        Task {
            await chat.latest(term, store: store)
            position.scrollTo(edge: .bottom)
        }
    }
    private func page() {
        guard !chat.paging, chat.history.before != nil else { return }
        Task { await chat.earlier(term, store: store) }
    }
    private func toggle(_ id: String) {
        pinTop = true
        chat.history.toggle(id)
        Task {
            try? await Task.sleep(nanoseconds: 350_000_000)
            pinTop = false
            if !atBottom, chat.contextSession == nil { chat.history.browse() }
        }
    }
    @ViewBuilder private func notices(limit noticeLimit: CGFloat) -> some View {
        if slashRequested && !slashOpen, let failure = commands.failure {
            ErrorBlock(message: failure.error?.message ?? "Could not load commands", hint: failure.error?.hint ?? "Check the host connection and retry.", command: "airship " + Shell.join(CLIArgs.full(["unit-commands", term.target, "--refresh"], host: term.host)), retry: {
                Task { await commands.load(term, identity: commandIdentity, store: store, refresh: true) }
            })
        }
        if let unit, let blocked = unit.blocked, blocked.kind == "limit" {
            LimitCard(term: term, unit: unit, blocked: blocked)
        }
        ForEach(proposals, id: \.1.id) { host, decision in
            DecisionCard(host: host, decision: decision, current: proposals.first?.1.id == decision.id && chat.dialog == nil)
        }
        if let dialog = chat.dialog {
            DialogCard(host: term.host, target: term.target, blocked: dialog, owner: store.unitForDisplay(term), terminalOutput: chat.dialogOutput, conversation: true)
                .id(dialog.fingerprint)
        }
        if let failure = chat.dialogFailure {
            ErrorBlock(message: failure.error?.message ?? "Could not read dialog", hint: failure.error?.hint ?? "Open Terminal to answer there.", command: "airship " + Shell.join(CLIArgs.full(["dialog", term.target], host: term.host)))
        }
        if let failure = chat.interruptFailure {
            ErrorBlock(message: failure.error?.message ?? "Could not interrupt turn", hint: failure.error?.hint ?? "Open Terminal to check the current turn.", command: "airship " + Shell.join(CLIArgs.full(["interrupt", term.target], host: term.host)))
        }
        if let failure = chat.queueFailure {
            ErrorBlock(message: failure.error?.message ?? "Could not change queue", hint: failure.error?.hint ?? "Reload the queue and try again.", command: "airship " + Shell.join(CLIArgs.full(chat.queueCommand, host: term.host)))
        }
        if let failure = chat.sendFailure {
            ErrorBlock(message: failure.error?.message ?? "Message was not sent", hint: failure.error?.hint ?? "Your draft is preserved. Try again when the unit is ready.", command: "airship " + Shell.join(CLIArgs.full(chat.sendUncertain ? chat.inspectionArguments() : chat.failedSendCommand, host: term.host)))
            if chat.sendUncertain {
                if let input = chat.inputs.last(where: { $0.fenced && $0.phase != .submitting }) {
                    AButton("Check delivery", kind: .quiet, size: .sm, loading: chat.inspecting) { Task { await chat.inspectInput(input, target: term, store: store) } }
                        .disabled(chat.inspecting)
                }
                AButton("Check Terminal", kind: .link, size: .sm) { store.terminalModes[term.id] = true }
            }
        }
        if let failure = chat.attachmentFailure {
            ErrorBlock(message: failure.error?.message ?? "Attachment failed", hint: failure.error?.hint,
                       command: "airship " + Shell.join(CLIArgs.full(chat.attachmentCommand, host: term.host)))
        }
        if chat.awaitingFirstTranscript {
            HStack {
                Text("Waiting for conversation history").textStyle(.caption).foregroundStyle(P.text3)
                Spacer()
                if chat.ended { AButton("Reconnect", kind: .quiet, size: .sm) { Task { await chat.open(term, store: store) } } }
                AButton("Open Terminal", kind: .link, size: .sm) { store.terminalModes[term.id] = true }
            }
        } else if let reason = chat.unavailable {
            ErrorBlock(message: "Chat unavailable", hint: reason, command: "airship " + Shell.join(CLIArgs.full(chat.command, host: term.host)))
            HStack {
                AButton("Retry", kind: .quiet, size: .sm) { Task { await chat.open(term, store: store) } }
                AButton("Open Terminal", kind: .link, size: .sm) { store.terminalModes[term.id] = true }
            }
        } else if let failure = chat.failure {
            ErrorBlock(message: failure.error?.message ?? "Could not load conversation", hint: failure.error?.hint ?? "Check the host connection and try again.", command: "airship " + Shell.join(CLIArgs.full(chat.command, host: term.host)))
            HStack {
                AButton("Retry", kind: .quiet, size: .sm) { Task { await chat.open(term, store: store) } }
                AButton("Open Terminal", kind: .link, size: .sm) { store.terminalModes[term.id] = true }
            }
        } else if chat.ended {
            HStack {
                Text("Conversation disconnected").textStyle(.caption).foregroundStyle(P.text3)
                AButton("Reconnect", kind: .quiet, size: .sm) { Task { await chat.open(term, store: store) } }
            }
        }
    }

    private var readOnlyFooter: some View {
        VStack(alignment: .leading, spacing: 8) {
            if chat.awaitingFirstTranscript {
                Text("Waiting for conversation history").textStyle(.caption).foregroundStyle(P.text3)
            } else if let reason = chat.unavailable {
                ErrorBlock(message: "Chat unavailable", hint: reason, command: "airship " + Shell.join(CLIArgs.full(chat.command, host: term.host)))
            } else if let failure = chat.failure {
                ErrorBlock(message: failure.error?.message ?? "Could not load conversation", hint: failure.error?.hint,
                           command: "airship " + Shell.join(CLIArgs.full(chat.command, host: term.host)))
            } else if chat.ended { Text("Conversation disconnected").textStyle(.caption).foregroundStyle(P.text2) }
            HStack {
                Text(unit?.isFinished == true ? "Finished conversation · read only" : "Agent conversation · read only").textStyle(.caption).foregroundStyle(P.text2)
                Spacer()
                if chat.unavailable != nil || chat.failure != nil || chat.ended {
                    AButton("Retry", kind: .quiet, size: .sm) { Task { await chat.open(term, store: store) } }
                }
                AButton("Open Terminal", kind: .link, size: .sm) { store.terminalModes[term.id] = true }
                if unit?.needsTakeover == true {
                    AButton("Take over", kind: .secondary, size: .sm, help: Shortcuts.help("Enable typing for this agent conversation", .takeOver)) {
                        store.takenOver.insert(store.takeoverKey(term))
                    }
                }
            }
        }.padding(.horizontal, Space.x24).padding(.vertical, Space.x12)
    }

    private func promptHeight(_ available: CGFloat) -> CGFloat {
        min(Space.scaled(min(144, max(60, CGFloat(chat.draft.components(separatedBy: "\n").count) * 20 + 24))), max(Space.scaled(60), available * 0.3))
    }
    private var working: Bool { ["working", "starting", "refreshing"].contains(activity ?? "") }
    @State private var noticeHeight: CGFloat = 260
    private func dock(prompt: CGFloat, noticeLimit: CGFloat, popupLimit: CGFloat) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            FileTransferFeedback(target: term)
            if !proposals.isEmpty || unit?.blocked?.kind == "limit" || chat.dialog != nil || chat.dialogFailure != nil || chat.sendFailure != nil || chat.interruptFailure != nil || chat.queueFailure != nil || chat.attachmentFailure != nil || chat.unavailable != nil || chat.failure != nil || chat.ended || (slashRequested && !slashOpen && commands.failure != nil) {
                ScrollView {
                    VStack(alignment: .leading, spacing: 12) { notices(limit: noticeLimit) }
                        .padding(3)
                        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { noticeHeight = $0 }
                }
                .frame(height: min(noticeHeight, noticeLimit))
                .defaultScrollAnchor(.top)
            }
            if chat.sending { Text("Requesting acceptance…").textStyle(.caption).foregroundStyle(P.text3) }
            if ActivityPresentation.active(activity) {
                TurnActivityLine(activity: activity, blocked: store.activityForDisplay(term.host, term.target)?.blocked ?? unit?.blocked?.kind, started: store.activityForDisplay(term.host, term.target)?.turnStart)
            }
            ChatQueue(target: term, unit: unit, chat: chat)
            VStack(spacing: 0) {
                ComposerAttachments(chat: chat, support: unit?.attachment_support)
                ChatPrompt(text: $chat.draft, autofocus: ShellState.shared.terminalAutofocus, enabled: true, onSend: { chat.send(term, store: store) }, drops: store.fileDrops, onFocusChange: { composerFocused = $0 }, argumentHint: commandHint, onCommandKey: commandKey)
                    .frame(height: prompt)
                    .padding(.horizontal, 14).padding(.top, 8)
                HStack(alignment: .bottom, spacing: 4) {
                    AIconButton("paperclip", size: .md, help: Shortcuts.find(.attachFiles).noKeyReason ?? "Attach files or images") {
                        chat.chooseAttachments(target: term, store: store)
                    }.padding(.leading, 10).padding(.bottom, 10)
                    ScrollView(.horizontal, showsIndicators: false) {
                        if let unit { UnitComposerBar(term: term, unit: unit).padding(.vertical, Space.x2) }
                    }.frame(maxWidth: .infinity, alignment: .leading).padding(.bottom, 10)
                    if activity == "working" || chat.interrupting {
                        AButton("Interrupt", kind: .secondary, size: .sm, key: Shortcuts.key(.interruptTurn), loading: chat.interrupting, help: unit?.interrupt_supported == false ? "Turn interruption is unavailable for this unit; open Terminal" : "Interrupt this turn; keep the conversation") { chat.interrupt(term, store: store) }
                            .disabled(chat.interrupting || unit?.interrupt_supported == false)
                            .padding(.bottom, 10)
                    }
                    AIconButton("arrow.up", size: .md, active: !chat.draft.isEmpty || !chat.draftAttachments.isEmpty, help: Shortcuts.help(working ? "Queue message; Return (Shift Return for a newline)" : "Send; Return (Shift Return for a newline)", .chatSend)) { chat.send(term, store: store) }
                        .disabled(!chat.canSubmit(term, store: store))
                        .padding(.trailing, 10).padding(.bottom, 10)
                }
            }
            .background(P.surface, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
            .stroked(P.borderStrong, radius: 16)
            .focusRing(composerFocused, radius: 16)
            .overlay(alignment: .topLeading) {
                if slashOpen {
                    SlashPopup(commands: commands, matches: slashMatches,
                               recovery: "airship " + Shell.join(CLIArgs.full(["unit-commands", term.target, "--refresh"], host: term.host)),
                               maximumHeight: popupLimit, complete: completeCommand) {
                        Task { await commands.load(term, identity: commandIdentity, store: store, refresh: true) }
                    }
                    .fixedSize(horizontal: false, vertical: true)
                    .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { slashHeight = $0 }
                    .offset(y: -slashHeight - 8).zIndex(10)
                }
            }
        }
        .frame(maxWidth: 720).padding(.horizontal, 24).padding(.top, 10).padding(.bottom, 12)
        .frame(maxWidth: .infinity).background(P.canvas)
    }
    private func completeCommand(_ row: ComposerCommand) {
        guard !commands.loading, commands.failure == nil, row.behavior != "unsupported" else { return }
        chat.draft = "/" + row.name + " "
        commands.dismissed = chat.draft
        NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
    }
    private func commandKey(_ event: NSEvent) -> Bool {
        guard slashOpen else { return false }
        if Shortcuts.find(.slashClose).chord?.match(event) != nil { commands.dismissed = chat.draft; return true }
        if Shortcuts.find(.slashNext).chord?.match(event) != nil || Shortcuts.find(.slashPrevious).chord?.match(event) != nil {
            guard !slashMatches.isEmpty else { return true }
            commands.selected = (commands.selected + (Shortcuts.find(.slashNext).chord?.match(event) != nil ? 1 : slashMatches.count - 1)) % slashMatches.count
            let row = slashMatches[commands.selected]
            NSAccessibility.post(element: NSApp as Any, notification: .announcementRequested,
                                 userInfo: [.announcement: "/\(row.name), \(row.description), \(row.source)", .priority: NSAccessibilityPriorityLevel.medium.rawValue])
            return true
        }
        if Shortcuts.find(.slashComplete).chord?.match(event) != nil || [36, 76].contains(event.keyCode) {
            if slashMatches.indices.contains(commands.selected) { completeCommand(slashMatches[commands.selected]) }
            return true
        }
        return false
    }
}
private struct ChatWaiting: View {
    let title: String
    @State private var delayed = false
    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(title).textStyle(.body).foregroundStyle(P.text2)
            Text("Loading conversation…").textStyle(.small).foregroundStyle(P.text3)
                .opacity(delayed ? 1 : 0)
                .accessibilityHidden(!delayed)
        }
        .frame(maxWidth: .infinity, minHeight: 200, alignment: .center)
        .task {
            do { try await Task.sleep(for: .milliseconds(150)) } catch { return }
            delayed = true
        }
    }
}

private struct ChatRevisionObserver: View {
    let history: ChatHistory
    let action: () -> Void
    var body: some View { Color.clear.onChange(of: history.revision) { _, _ in action() } }
}

private struct ChatScrollGeometry: Equatable { var offset: CGFloat; var bottom: Bool; var top: Bool; var outside: Bool }

struct ChatEventRow: View, Equatable {
    @Environment(AirshipStore.self) private var store
    @FocusState private var toolFocused: Bool
    let item: ChatItem
    var expanded = false
    var findQuery = ""
    var currentMatch: NSRange?
    var onToggle: () -> Void = {}
    var onFull: () -> Void = {}
    init(item: ChatItem, expanded: Bool = false, findQuery: String = "", currentMatch: NSRange? = nil, onToggle: @escaping () -> Void = {}, onFull: @escaping () -> Void = {}) {
        self.item = item; self.expanded = expanded
        self.findQuery = findQuery; self.currentMatch = currentMatch
        self.onToggle = onToggle; self.onFull = onFull
    }
    static func == (lhs: Self, rhs: Self) -> Bool { lhs.item == rhs.item && lhs.expanded == rhs.expanded && lhs.findQuery == rhs.findQuery && lhs.currentMatch == rhs.currentMatch }
    private var open: Bool { expanded || currentMatch != nil }
    private var text: String { item.event.text ?? "" }
    private func markdown(_ tone: String = "text") -> some View {
        MessageText(text: MessageRender.markdown(item.document, source: text, tone: tone), query: findQuery, active: activeOccurrence)
    }
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            switch item.event.kind {
            case "user":
                HStack {
                    Spacer(minLength: 64)
                    VStack(alignment: .leading, spacing: 6) {
                        if !text.isEmpty {
                            MessageText(text: MessageRender.plain(text), query: findQuery, active: activeOccurrence, hugs: true)
                        }
                        if let attachments = item.event.attachments, !attachments.isEmpty { SentAttachments(items: attachments) }
                    }.padding(.horizontal, 14).padding(.vertical, 10)
                        .background(P.inset, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                }
            case "thinking":
                VStack(alignment: .leading, spacing: 8) {
                    AButton(expanded ? "Hide thinking" : "Thinking", kind: .quiet, size: .sm, glyph: expanded ? .chevronDown : .chevronRight, action: onToggle)
                    if open { markdown("text2") }
                }
            case "tool": tool
            case "notice" where isLongNotice:
                longNotice
            case "notice":
                HStack(spacing: 12) {
                    Rectangle().fill(P.border).frame(height: 1)
                    Text(FindText.highlighted(item.event.text ?? "Session updated", query: findQuery, current: currentMatch)).textStyle(.caption).foregroundStyle(P.text3).fixedSize(horizontal: false, vertical: true)
                    Rectangle().fill(P.border).frame(height: 1)
                }.padding(.vertical, 4)
            default:
                markdown()
            }
            if item.event.truncated == true { AButton("Load full message", kind: .quiet, size: .sm, action: onFull) }
        }
    }
    private var isLongNotice: Bool { text.count > 160 || text.contains("\n") }
    private var longNoticeTitle: String {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.hasPrefix("This session is being continued") || trimmed.localizedCaseInsensitiveContains("summary") && trimmed.count > 400 { return "Summary of earlier conversation" }
        let first = trimmed.split(separator: "\n", maxSplits: 1).first.map(String.init) ?? trimmed
        return first.count > 80 ? String(first.prefix(79)) + "…" : first
    }
    private var longNotice: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 12) {
                Rectangle().fill(P.border).frame(height: 1)
                AButton(longNoticeTitle, kind: .quiet, size: .sm, glyph: open ? .chevronDown : .chevronRight, action: onToggle).fixedSize()
                    .accessibilityLabel(longNoticeTitle).accessibilityValue(open ? "Expanded" : "Collapsed")
                Rectangle().fill(P.border).frame(height: 1)
            }
            if open {
                markdown("text2")
                    .frame(maxWidth: .infinity, alignment: .leading).padding(16)
                    .background(P.inset, in: RoundedRectangle(cornerRadius: 12, style: .continuous)).stroked(P.border, radius: 12)
            }
        }.padding(.vertical, 4)
    }
    private var activeOccurrence: Int? { currentMatch.flatMap { FindText.ranges(FindText.content(item.event), findQuery).firstIndex(of: $0) } }
    private func fieldHighlight(_ value: String, offset: Int) -> AttributedString {
        let local = currentMatch.flatMap { match -> NSRange? in
            let start = match.location - offset
            return start >= 0 && start + match.length <= (value as NSString).length ? NSRange(location: start, length: match.length) : nil
        }
        return FindText.highlighted(value, query: findQuery, current: local)
    }
    private var toolTitle: String { item.event.tool?.title ?? item.event.tool?.name ?? "Tool call" }
    private var tool: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button { store.chat.selectedToolID = item.id; onToggle() } label: {
                HStack(spacing: 10) {
                    Image(systemName: toolGlyph).font(.appSystem(size: 12)).foregroundStyle(P.text3).frame(width: 16)
                    Text(fieldHighlight(toolTitle, offset: 0)).font(.appSystem(size: 12, design: .monospaced)).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle)
                    Spacer(minLength: 4)
                    if item.event.tool?.status == "running" { ASpinner(size: 10, color: P.text3) }
                    if item.event.tool?.status != "ok" {
                        Text(toolStatus).textStyle(.caption).foregroundStyle(item.event.tool?.status == "error" ? P.badFg : P.text3)
                    }
                    GlyphView(glyph: expanded ? .chevronDown : .chevronRight, size: .sm, color: P.text3)
                }.padding(.horizontal, 12).frame(height: Space.scaled(32)).contentShape(Rectangle())
            }.buttonStyle(AChatToolStyle()).accessibilityLabel("\(item.event.tool?.title ?? "Tool") · \(toolStatus)").accessibilityValue(expanded ? "Expanded" : "Collapsed")
            .focused($toolFocused).focusEffectDisabled().focusRing(toolFocused)
            .help(Shortcuts.help(toolTitle + "; Space when focused", .toolToggle))
            .onChange(of: toolFocused) { _, focused in
                ShellState.shared.chatToolFocused = focused
                if focused { store.chat.selectedToolID = item.id }
            }
            .onDisappear { if toolFocused { ShellState.shared.chatToolFocused = false } }
            if open {
                VStack(alignment: .leading, spacing: 0) {
                    if !item.diff.isEmpty {
                        detail(MessageRender.diff(item.diff, source: item.event.tool?.result?.diff ?? ""), lines: item.diff.count)
                    }
                    if let output = item.event.tool?.result?.text, !output.isEmpty {
                        detail(MessageRender.plain(output, size: 11, mono: true, tone: "text2"), lines: output.utf8.count / 60)
                    }
                    HStack {
                        Text(item.event.tool?.name ?? "Tool").textStyle(.caption).foregroundStyle(P.text3)
                        Spacer()
                        AButton("Copy", kind: .quiet, size: .sm) { copyText(item.event.tool?.result?.diff ?? item.event.tool?.result?.text ?? "") }
                    }.padding(.horizontal, 12).padding(.vertical, 4)
                }.background(P.inset).hairline(.top)
            }
        }.background(P.surface, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous)).stroked(P.border, radius: Radius.r3)
            .clipShape(RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
    }
    @ViewBuilder private func detail(_ content: NSAttributedString, lines: Int) -> some View {
        let body = MessageText(text: content, query: findQuery).padding(12)
        if lines > 24 { ScrollView(.vertical) { body }.frame(height: Space.scaled(360)) } else { body }
    }
    private var toolStatus: String {
        switch item.event.tool?.status { case "running": return "Running"; case "error": return "Failed"; case "ok": return "Done"; default: return "Tool" }
    }
    private var toolGlyph: String {
        switch item.event.tool?.category {
        case "shell": return "terminal"; case "edit": return "pencil.line"; case "read": return "doc.text"; case "search": return "magnifyingglass"; case "web": return "globe"; case "task": return "arrow.triangle.branch"; case "plan": return "list.bullet"; default: return "wrench"
        }
    }
}

struct ChatUnitMenu: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    let unit: Unit
    @State private var details = false
    @State private var actionsOpen = false
    var body: some View {
        AIconButton("ellipsis", help: "Unit actions") { actionsOpen.toggle() }
        .popover(isPresented: $actionsOpen, arrowEdge: .bottom) {
            AMenu(items: Self.items(term, unit, store, details: { details = true }), onClose: { actionsOpen = false }).frame(width: 300)
        }
        .popover(isPresented: $details, arrowEdge: .bottom) { PanelUnitDetails(host: term.host, unit: unit) }
        .onChange(of: details) { _, open in
            if KeyRouter.debug { NSLog("Airship keys: details %@ %@", RowID.unit(host: term.host, name: unit.displayName).key, open ? "open" : "closed") }
        }
        .onChange(of: ShellState.shared.detailsRequest) { _, request in
            if request == .unit(host: term.host, name: unit.displayName) {
                ShellState.shared.detailsRequest = nil; details = true
            }
        }
    }
    @MainActor static func items(_ term: TermTarget, _ unit: Unit, _ store: AirshipStore, details: @escaping () -> Void) -> [AMenuItem] {
        [AMenuItem(store.explorerOpen ? "Hide Explorer" : "Show Explorer", key: Shortcuts.key(.toggleExplorer)) { store.toggleExplorer() },
         AMenuItem(Shortcuts.find(.details).title, key: Shortcuts.find(.details).menuEquivalent?.description) { details() },
         AMenuItem(Shortcuts.find(.restart).title, key: Shortcuts.key(.restart), separatorBefore: true) { store.perform(["restart", unit.commandTarget], host: term.host) }]
        + store.hosts.filter { store.movesEnabled && $0 != term.host && unit.isDraggable }.map { host in
            AMenuItem("Move to \(store.label(host))") { store.sheet = .move(PendingMove(source: MoveSource(host: term.host, name: unit.displayName, unitID: unit.unit_id), to: host)) }
        }
        + [AMenuItem(Shortcuts.find(.stop).title, key: Shortcuts.key(.stop), destructive: true, separatorBefore: true) { UnitActions.stop(term.host, unit, store) },
           AMenuItem(Shortcuts.find(.closeToHistory).title, key: Shortcuts.key(.closeToHistory), destructive: true) { UnitActions.close(term.host, unit, store) }]
    }

}
