import SwiftUI
import AppKit

struct UnitWorkspace: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    private var terminalMode: Bool { term.isPane || store.terminalModes[term.id] == true }
    private var unit: Unit? { store.unitForDisplay(term) }
    private var dialogBlocked: Blocked? { unit?.blocked.flatMap { $0.kind == "limit" ? nil : $0 } }
    var body: some View {
        Group {
            if terminalMode { TerminalPane(term: term) }
            else if let unit, store.historyHit == nil, unit.isCommand || unit.isFinished && unit.isProgrammatic {
                LaneDetail(term: term, unit: unit)
            } else { ChatPane(term: term, chat: store.chat) }
        }
        .task(id: "\(store.chat.projectionIdentity(term, store: store))|\(terminalMode)|\(store.chatVisible)|\(store.termGeneration)|\(store.historyHit?.id ?? "")|\(unit?.isCommand == true)|\(store.chat.sessionIdentity(term, store: store))") {
            guard !Task.isCancelled, store.terminal?.id == term.id else { return }
            guard store.chatVisible, !terminalMode else { store.chat.close(); return }
            if let hit = store.historyHit, hit.host == term.host, hit.unit == term.target, !terminalMode {
                await store.chat.showHit(hit, target: term, store: store)
                return
            }
            guard !Task.isCancelled, store.terminal?.id == term.id, !terminalMode, store.chatVisible else { return }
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
    @State private var visibleEvent: String?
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
    private var liveUnit: Bool { store.units.contains { $0.0 == term.host && $0.1.displayName == term.target } }
    private var activity: String? { store.units.first { $0.0 == term.host && $0.1.displayName == term.target }?.1.activity }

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
                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 0) {
                            if chat.history.before != nil {
                                AButton(chat.paging ? "Loading earlier…" : "Earlier messages", kind: .quiet, size: .sm, help: Shortcuts.help("Earlier history", .chatEarlier)) { page(proxy) }
                                    .frame(maxWidth: .infinity)

                            }
                            if chat.loading {
                                Text("Loading conversation…").textStyle(.small).foregroundStyle(P.text3).padding(.top, 32)
                            } else if store.canCompose(term) && chat.inputs.isEmpty && chat.history.items.isEmpty && chat.failure == nil && chat.unavailable == nil {
                                VStack(alignment: .leading, spacing: 8) {
                                    Text("What shall we work on?").font(.appSystem(size: 22, weight: .medium)).foregroundStyle(P.text)
                                    Text("Send a message to get started.").textStyle(.body).foregroundStyle(P.text3)
                                }.frame(maxWidth: .infinity, minHeight: 200, alignment: .center).padding(.top, 32)
                            }
                            ForEach(chat.history.items) { item in
                                ChatEventRow(item: item, expandedByDefault: store.chatPreviewExpanded, findQuery: chat.find.open ? chat.find.query : "", currentMatch: chat.find.open && chat.find.current?.event == item.id ? chat.find.current?.range : nil) {
                                    Task { await chat.full(item.event, target: term, store: store) }
                                }.equatable().padding(.bottom, Space.scaled(item.event.kind == "tool" ? 6 : item.event.kind == "thinking" ? 8 : 24)).id(item.id)
                            }
                            if let notice = chat.interruptNotice {
                                ChatEventRow(item: ChatItem(TranscriptEvent(id: "interrupt-notice", kind: "notice", text: notice))).padding(.bottom, 12)
                            }
                            ForEach(chat.visibleInputs(unit)) { input in
                                VStack(alignment: .leading, spacing: 6) {
                                    Text(input.queuedText ?? input.text).textStyle(.body).foregroundStyle(P.text2).textSelection(.enabled)
                                    if !input.attachments.isEmpty { Text(input.attachments.map(\.name).joined(separator: ", ")).textStyle(.caption).foregroundStyle(P.text3) }
                                    Text(chat.inputLabel(input)).textStyle(.caption).foregroundStyle(P.text3)
                                    if input.fenced && input.phase != .submitting {
                                        AButton("Check delivery", kind: .quiet, size: .sm, loading: chat.inspecting) {
                                            Task { await chat.inspectInput(input, target: term, store: store) }
                                        }.disabled(chat.inspecting)
                                    }
                                }.padding(.bottom, Space.x16)
                            }
                            Color.clear.frame(height: 1).id("chat-bottom")
                        }
                        .scrollTargetLayout()
                        .frame(maxWidth: 720, alignment: .leading)
                        .padding(.horizontal, 28).padding(.top, 28).padding(.bottom, 12)
                        .frame(maxWidth: .infinity)
                    }
                    // Isolate selectable text layers before clipping below the native toolbar.
                    .compositingGroup().clipped()
                    .padding(.top, 1)
                    .scrollPosition($position)
                    .defaultScrollAnchor(.bottom, for: .initialOffset)
                    .defaultScrollAnchor(chat.history.browsing ? nil : .bottom, for: .sizeChanges)
                    .onScrollPhaseChange { _, phase in
                        userScrolling = phase == .interacting || phase == .tracking || phase == .decelerating
                        if phase == .idle && atBottom && chat.history.pending == 0 { chat.history.browsing = false }
                    }
                    .onScrollGeometryChange(for: ChatScrollGeometry.self) { geometry in
                        ChatScrollGeometry(offset: geometry.contentOffset.y, bottom: geometry.contentSize.height - geometry.visibleRect.maxY < 48, top: geometry.visibleRect.minY < 50, height: geometry.containerSize.height)
                    } action: { old, new in
                        if new.height != old.height { settle(proxy) }
                        atBottom = new.bottom
                        if userScrolling && new.offset < old.offset - 2 && !new.bottom { chat.history.browsing = true }
                        if userScrolling && new.top && !old.top && chat.history.browsing { page(proxy) }
                    }
                    .onScrollTargetVisibilityChange(idType: String.self, threshold: 0.01) { ids in
                        let visible = Set(ids)
                        visibleEvent = chat.history.items.first { visible.contains($0.id) }?.id
                        if KeyRouter.debug { NSLog("Airship keys: chat visible %d", visibleEvent == nil ? 0 : 1) }
                    }
                    .onChange(of: ZoomState.shared.level) { _, _ in settle(proxy) }
                    .onChange(of: chat.history.revision) { _, _ in
                        chat.observeQueue(chat.queue(unit), target: term)
                        chat.find.update(chat.history.items)
                        if let anchor = chat.contextAnchor {
                            DispatchQueue.main.async { if chat.contextAnchor == anchor { proxy.scrollTo(anchor, anchor: .top); chat.contextAnchor = nil } }
                        }
                        else if store.mock, let anchor = store.chatPreviewAnchor {
                            chat.history.browsing = true
                            DispatchQueue.main.async { proxy.scrollTo(anchor, anchor: .top) }
                        } else if !chat.history.browsing {
                            Task { @MainActor in
                                await Task.yield()
                                guard store.terminal?.id == term.id, !chat.history.browsing else { return }
                                proxy.scrollTo("chat-bottom", anchor: .bottom)
                            }
                        }
                    }
                    .onChange(of: chat.find.revision) { _, _ in
                        if let match = chat.find.current {
                            chat.history.browsing = true
                            DispatchQueue.main.async { if chat.find.current == match { proxy.scrollTo(match.event, anchor: .top) } }
                        }
                    }
                    .onReceive(NotificationCenter.default.publisher(for: .airshipChatAction)) { note in
                        guard let id = note.object as? ShortcutID else { return }
                        if id == .chatEarlier { page(proxy) }
                        if id == .chatLatest { Task { await chat.latest(term, store: store); position.scrollTo(edge: .bottom) } }
                    }
                    .overlay(alignment: .bottom) {
                        if chat.history.browsing && chat.contextSession == nil {
                            AButton("Jump to latest" + (chat.history.pending > 0 ? " · \(chat.history.pending)" : ""), kind: .secondary, size: .sm, help: Shortcuts.help("Jump to latest", .chatLatest)) {
                                Task { await chat.latest(term, store: store); position.scrollTo(edge: .bottom) }
                            }.padding(.bottom, 8)
                        }
                    }
                    // The composer is a bottom inset, so growing it never resizes the lazy transcript viewport.
                    .safeAreaInset(edge: .bottom, spacing: 0) {
                        if chat.contextSession == nil && !store.canCompose(term) { readOnlyFooter.background(P.canvas) }
                        if chat.contextSession == nil && store.canCompose(term) { dock(prompt: prompt, noticeLimit: max(100, geometry.size.height - prompt - 110 - transcriptFloor - (working ? 36 : 0)), popupLimit: max(80, min(300, geometry.size.height - prompt - 120)))
                            .background(P.canvas) }
                    }
                    .onChange(of: prompt) { _, _ in
                        guard !chat.history.browsing else { return }
                        DispatchQueue.main.async { proxy.scrollTo("chat-bottom", anchor: .bottom) }
                    }
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .background(P.canvas)
        .clipped()
        .accessibilityLabel("Conversation with \(term.title)")
        .modifier(FileDropZone(target: term, destination: .chat, highlightFromComposer: true, enabled: store.canCompose(term)))
        .task(id: commandIdentity + "|\(slashRequested)|\(store.canCompose(term))") {
            commands.invalidate(commandIdentity)
            if store.canCompose(term) && slashRequested { await commands.load(term, identity: commandIdentity, store: store) }
        }
        .onChange(of: unit?.session_id) { _, _ in chat.selectDraft(term, store: store) }
        .onChange(of: commands.selected) { _, _ in chat.persistDraft() }
        .onChange(of: commands.dismissed) { _, _ in chat.persistDraft() }
        .onChange(of: chat.queueOverride, initial: true) { _, _ in chat.observeQueue(chat.queue(unit), target: term) }
        .onChange(of: unit?.queue) { _, value in
            if (value?.revision ?? 0) >= (chat.queueOverride?.revision ?? 0) { chat.queueOverride = nil }
            chat.observeQueue(chat.queue(unit), target: term)
        }
    }
    private func settle(_ proxy: ScrollViewProxy) {
        // Reflow invalidates the lazy stack's estimated offsets. Resolve a concrete
        // message after layout, keeping the reading location or the live tail.
        let browsing = chat.history.browsing
        let target = browsing ? visibleEvent : "chat-bottom"
        DispatchQueue.main.async {
            if let target { proxy.scrollTo(target, anchor: browsing ? .top : .bottom) }
        }
    }
    private func page(_ proxy: ScrollViewProxy) {
        guard !chat.paging, chat.history.before != nil else { return }
        let anchor = chat.history.items.first?.id
        Task {
            await chat.earlier(term, store: store)
            if let anchor { proxy.scrollTo(anchor, anchor: .top) }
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
            if working {
                HStack(spacing: 6) {
                    Circle().fill(P.accent).frame(width: 5, height: 5)
                    Text(activity == "working" ? "Working" : activity == "starting" ? "Starting" : "Refreshing context").textStyle(.caption).foregroundStyle(P.text3)
                    Spacer()

                }
            }
            ChatQueue(target: term, unit: unit, chat: chat)
            VStack(spacing: 0) {
                ComposerAttachments(chat: chat, support: unit?.attachment_support)
                ChatPrompt(text: $chat.draft, autofocus: ShellState.shared.terminalAutofocus, enabled: true, onSend: { chat.send(term, store: store) }, onFiles: { urls in
                    store.stageFiles(urls, target: term, destination: .chat)
                }, onImage: { data in
                    chat.attachImage(data, target: term, store: store)
                }, onFileHover: { store.fileDropHover = $0 ? term.id : nil }, onFocusChange: { composerFocused = $0 }, argumentHint: commandHint, onCommandKey: commandKey)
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
private struct ChatScrollGeometry: Equatable { var offset: CGFloat; var bottom: Bool; var top: Bool; var height: CGFloat }

struct ChatEventRow: View, Equatable {
    @Environment(AirshipStore.self) private var store
    @FocusState private var toolFocused: Bool
    let item: ChatItem
    var expandedByDefault = false
    var onFull: () -> Void = {}
    var findQuery = ""
    var currentMatch: NSRange?
    @State private var outputWidth: CGFloat = 300
    @State private var expanded: Bool
    init(item: ChatItem, expandedByDefault: Bool = false, findQuery: String = "", currentMatch: NSRange? = nil, onFull: @escaping () -> Void = {}) {
        self.findQuery = findQuery; self.currentMatch = currentMatch
        self.item = item; self.expandedByDefault = expandedByDefault; self.onFull = onFull
        _expanded = State(initialValue: expandedByDefault && item.event.tool?.category == "edit")
    }
    static func == (lhs: Self, rhs: Self) -> Bool { lhs.item == rhs.item && lhs.expandedByDefault == rhs.expandedByDefault && lhs.findQuery == rhs.findQuery && lhs.currentMatch == rhs.currentMatch }
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            switch item.event.kind {
            case "user":
                HStack {
                    Spacer(minLength: 64)
                    VStack(alignment: .leading, spacing: 6) {
                        if let text = item.event.text, !text.isEmpty {
                            Text(FindText.highlighted(text, query: findQuery, current: currentMatch)).font(.appSystem(size: 14)).lineSpacing(Space.x4).textSelection(.enabled).foregroundStyle(P.text)
                        }
                        if let attachments = item.event.attachments, !attachments.isEmpty { SentAttachments(items: attachments) }
                    }.padding(.horizontal, 16).padding(.vertical, 12)
                        .background(P.inset, in: RoundedRectangle(cornerRadius: 14, style: .continuous)).stroked(P.border, radius: 14)
                }
            case "thinking":
                VStack(alignment: .leading, spacing: 8) {
                    AButton(expanded ? "Hide thinking" : "Thinking", kind: .quiet, size: .sm, glyph: expanded ? .chevronDown : .chevronRight) { expanded.toggle() }
                    if expanded || currentMatch != nil { MarkdownBlocks(blocks: item.blocks, findQuery: findQuery, activeOccurrence: activeOccurrence).foregroundStyle(P.text2) }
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
                MarkdownBlocks(blocks: item.blocks, findQuery: findQuery, activeOccurrence: activeOccurrence)
            }
            if item.event.truncated == true { AButton("Load full message", kind: .quiet, size: .sm, action: onFull) }
        }
    }
    /// Compaction summaries and other multi-paragraph notices collapse to one divider row; the body opens in a card.
    private var isLongNotice: Bool { let text = item.event.text ?? ""; return text.count > 160 || text.contains("\n") }
    private var longNoticeTitle: String {
        let text = (item.event.text ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        if text.hasPrefix("This session is being continued") || text.localizedCaseInsensitiveContains("summary") && text.count > 400 { return "Summary of earlier conversation" }
        let first = text.split(separator: "\n", maxSplits: 1).first.map(String.init) ?? text
        return first.count > 80 ? String(first.prefix(79)) + "…" : first
    }
    private var longNotice: some View {
        let open = expanded || currentMatch != nil
        return VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 12) {
                Rectangle().fill(P.border).frame(height: 1)
                AButton(longNoticeTitle, kind: .quiet, size: .sm, glyph: open ? .chevronDown : .chevronRight) { expanded.toggle() }.fixedSize()
                    .accessibilityLabel(longNoticeTitle).accessibilityValue(open ? "Expanded" : "Collapsed")
                Rectangle().fill(P.border).frame(height: 1)
            }
            if open {
                MarkdownBlocks(blocks: item.blocks, findQuery: findQuery, activeOccurrence: activeOccurrence)
                    .foregroundStyle(P.text2).textSelection(.enabled)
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
    private var toolOutputOffset: Int { (toolTitle as NSString).length + 1 }
    private var tool: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button { store.chat.selectedToolID = item.id; expanded.toggle() } label: {
                HStack(spacing: 10) {
                    Image(systemName: toolGlyph).font(.appSystem(size: 12)).foregroundStyle(P.text3).frame(width: 16)
                    Text(fieldHighlight(toolTitle, offset: 0)).font(.appSystem(size: 12, design: .monospaced)).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle)
                    Spacer(minLength: 4)
                    Text(toolStatus).textStyle(.caption).foregroundStyle(item.event.tool?.status == "error" ? P.badFg : P.text3)
                    GlyphView(glyph: expanded ? .chevronDown : .chevronRight, size: .sm).foregroundStyle(P.text3)
                }.padding(.horizontal, 12).frame(height: Space.scaled(36)).contentShape(Rectangle())
            }.buttonStyle(AChatToolStyle()).accessibilityLabel("\(item.event.tool?.title ?? "Tool") · \(toolStatus)").accessibilityValue(expanded ? "Expanded" : "Collapsed")
            .focused($toolFocused).focusEffectDisabled().focusRing(toolFocused)
            .help(Shortcuts.help((item.event.tool?.title ?? item.event.tool?.name ?? "Tool call") + "; Space when focused", .toolToggle))
            .onChange(of: toolFocused) { _, focused in
                ShellState.shared.chatToolFocused = focused
                if focused { store.chat.selectedToolID = item.id }
            }
            .onDisappear { if toolFocused { ShellState.shared.chatToolFocused = false } }
            .onReceive(NotificationCenter.default.publisher(for: .airshipChatAction)) { note in
                if note.object as? ShortcutID == .toolToggle, store.chat.selectedToolID == item.id { expanded.toggle() }
            }
            if expanded || currentMatch != nil {
                VStack(alignment: .leading, spacing: 0) {
                    if !item.diff.isEmpty {
                        ScrollView(.horizontal) {
                            VStack(alignment: .leading, spacing: 0) {
                                ForEach(Array(item.diff.enumerated()), id: \.offset) { _, line in
                                    Text(FindText.highlighted(line.isEmpty ? " " : line, query: findQuery)).font(.appSystem(size: 11, design: .monospaced)).textSelection(.enabled)
                                        .foregroundStyle(addition(line) ? P.okFg : removal(line) ? P.badFg : P.text2)
                                        .frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, 12).padding(.vertical, 2)
                                        .background(addition(line) ? P.okSoft : removal(line) ? P.badSoft : P.inset)
                                }
                            }.frame(minWidth: outputWidth, alignment: .leading)
                        }
                    }
                    if let output = item.event.tool?.result?.text, !output.isEmpty {
                        ScrollView(.horizontal) { Text(fieldHighlight(output, offset: toolOutputOffset)).font(.appSystem(size: 11, design: .monospaced)).foregroundStyle(P.text2).textSelection(.enabled).padding(12) }
                    }
                    HStack {
                        Text(item.event.tool?.name ?? "Tool").textStyle(.caption).foregroundStyle(P.text3)
                        Spacer()
                        AButton("Copy", kind: .quiet, size: .sm) { copyText(item.event.tool?.result?.diff ?? item.event.tool?.result?.text ?? "") }
                    }.padding(.horizontal, 12).padding(.vertical, 4)
                }.background(P.inset).hairline(.top)
            }
        }.background(P.surface, in: RoundedRectangle(cornerRadius: 8)).stroked(P.border, radius: 8)
            .clipShape(RoundedRectangle(cornerRadius: 8))
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { outputWidth = $0 }
    }
    private func addition(_ line: String) -> Bool { line.hasPrefix("+") && !line.hasPrefix("+++") }
    private func removal(_ line: String) -> Bool { line.hasPrefix("-") && !line.hasPrefix("---") }
    private var toolStatus: String {
        switch item.event.tool?.status { case "running": return "Running"; case "error": return "Failed"; case "ok": return "Done"; default: return "Tool" }
    }
    private var toolGlyph: String {
        switch item.event.tool?.category {
        case "shell": return "terminal"; case "edit": return "pencil.line"; case "read": return "doc.text"; case "search": return "magnifyingglass"; case "web": return "globe"; case "task": return "arrow.triangle.branch"; case "plan": return "list.bullet"; default: return "wrench"
        }
    }
}

struct MarkdownBlocks: View {
    let blocks: [ChatBlock]
    var findQuery = ""
    var activeOccurrence: Int?
    private func active(_ block: ChatBlock) -> Int? {
        activeOccurrence.map { $0 - blocks.prefix { $0.id != block.id }.reduce(0) { $0 + FindText.ranges(String($1.rich.characters), findQuery).count } }
    }
    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            ForEach(blocks) { block in
                if block.kind.hasPrefix("code:") {
                    VStack(alignment: .leading, spacing: 0) {
                        HStack {
                            Text(String(block.kind.dropFirst(5))).textStyle(.caption).foregroundStyle(P.text3)
                            Spacer()
                            AButton("Copy code", kind: .quiet, size: .sm) { copyText(block.text) }
                        }.padding(.horizontal, 12).padding(.vertical, 4)
                        ScrollView(.horizontal) {
                            Text(FindText.highlighted(AttributedString(block.text), query: findQuery, active: active(block))).font(.appSystem(size: 12, design: .monospaced)).foregroundStyle(P.text).textSelection(.enabled).padding(12)
                        }
                    }.background(P.inset, in: RoundedRectangle(cornerRadius: 8)).stroked(P.border, radius: 8)
                } else {
                    Text(FindText.highlighted(AType.richText(block.rich), query: findQuery, active: active(block))).font(.appSystem(size: block.kind == "h1" ? 21 : block.kind == "h2" ? 17 : block.kind == "h3" ? 15 : 14, weight: block.kind.hasPrefix("h") ? .semibold : .regular))
                        .lineSpacing(Space.scaled(5)).foregroundStyle(P.text).tint(P.accentText).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading).fixedSize(horizontal: false, vertical: true)
                }
            }
        }
    }
}


/// Keep the conversation toolbar short enough to retain New and Search in a narrow window.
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
        + store.hosts.filter { $0 != term.host && unit.isDraggable }.map { host in
            AMenuItem("Move to \(store.label(host))") { store.sheet = .move(PendingMove(source: MoveSource(host: term.host, name: unit.displayName, unitID: unit.unit_id), to: host)) }
        }
        + [AMenuItem(Shortcuts.find(.stop).title, key: Shortcuts.key(.stop), destructive: true, separatorBefore: true) { UnitActions.stop(term.host, unit, store) },
           AMenuItem(Shortcuts.find(.closeToHistory).title, key: Shortcuts.key(.closeToHistory), destructive: true) { UnitActions.close(term.host, unit, store) }]
    }

}
