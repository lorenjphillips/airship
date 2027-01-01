import SwiftUI
import AppKit
struct SessionWorkspace: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    private var terminalMode: Bool { store.showsTerminal(term) }
    private var unit: Unit? { store.unitForDisplay(term) }
    var body: some View {
        Group {
            if terminalMode { TerminalPane(term: term) }
            else if let unit, store.historyHit == nil, unit.isCommand || unit.isFinished && unit.isLane {
                LaneDetail(term: term, unit: unit)
            } else { ChatPane(term: term, chat: store.chat) }
        }
        .modifier(FileDropTarget(target: term))
        .task(id: "\(store.chat.projectionIdentity(term, store: store))|\(terminalMode)|\(store.sessionSurfaceVisible)|\(store.termGeneration)|\(store.historyHit?.id ?? "")|\(unit?.isCommand == true)|\(store.chat.sessionIdentity(term, store: store))") {
            guard !Task.isCancelled, store.terminal?.id == term.id else { return }
            guard store.sessionSurfaceVisible, !terminalMode else { store.chat.close(waitForDrafts: false); return }
            if let hit = store.historyHit, hit.host == term.host, hit.unit == term.target {
                await store.chat.showHit(hit, target: term, store: store)
                return
            }
            guard unit?.isCommand != true else { store.chat.close(); return }
            await store.chat.open(term, store: store, restarting: false)
        }
        .task(id: ChatDialogRequest(term, store: store)) {
            await store.chat.readDialog(term, store: store)
        }
        .onDisappear { if store.terminal?.id == term.id { store.chat.close() } }
    }
}

struct ChatPane: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    @Bindable var chat: ChatSession
    @State private var viewportHeight: CGFloat = 600
    @State private var promptHeight = Space.scaled(60)
    @State private var scroll = ChatScroll()
    @State private var disclosure = ChatDisclosure()
    private static let transcriptID = "transcript"
    @State private var composerFocused = false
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
        ScrollViewReader { proxy in
            let transcriptFloor = min(Space.scaled(120), viewportHeight * 0.25)
            let promptCap = min(Space.scaled(144), max(Space.scaled(60), viewportHeight * 0.3))
            let queue = chat.queueProjection(unit)
            VStack(spacing: 0) {
                if chat.find.open { ConversationFindBar(term: term, find: chat.find) }
                if chat.contextSession != nil {
                    HStack {
                        Text("Earlier conversation · read only").textStyle(.caption).foregroundStyle(P.text3)
                        Spacer()
                        AButton(liveUnit ? "Return to latest" : "Close history", kind: .quiet, size: .sm) {
                            if liveUnit { latest(proxy) } else { store.closeTerminal() }
                        }
                    }.padding(.horizontal, Space.x24).padding(.vertical, Space.x4)
                    if let failure = chat.failure {
                        ErrorBlock(message: failure.error?.message ?? "Could not load this history match", hint: failure.error?.hint ?? "Search again to refresh this anchor.", command: "airship " + Shell.join(CLIArgs.full(chat.command, host: term.host)), retry: {
                            if let hit = store.historyHit { Task { await chat.showHit(hit, target: term, store: store) } }
                        }).padding(.horizontal, Space.x24)
                    }
                    if let hit = store.historyHit, !chat.find.matchedEvents.contains(hit.event_id) {
                        Text(FindText.snippet(hit, query: chat.find.query)).textStyle(.small).foregroundStyle(P.text2)
                            .lineLimit(3).frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, Space.x24).padding(.vertical, Space.x4)
                    }
                }
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 0) {
                        if chat.history.canPage {
                            AButton(chat.paging ? "Loading earlier…" : "Earlier messages", kind: .quiet, size: .sm, help: Shortcuts.help("Earlier history", .chatEarlier)) { page(proxy) }
                                .frame(maxWidth: .infinity)
                        }
                        if starting == nil && chat.loading && chat.inputs.isEmpty && chat.history.items.isEmpty {
                            ChatWaiting(title: store.displayTitle(term)).id(term.id)
                        } else if starting == nil && store.canCompose(term) && chat.inputs.isEmpty && chat.history.items.isEmpty && chat.failure == nil && chat.unavailable == nil {
                            VStack(alignment: .leading, spacing: 8) {
                                Text("What shall we work on?").font(.appSystem(size: 22, weight: .medium)).foregroundStyle(P.text)
                                Text("Send a message to get started.").textStyle(.body).foregroundStyle(P.text3)
                            }.frame(maxWidth: .infinity, minHeight: 200, alignment: .center).padding(.top, 32)
                        }
                        let expanded = chat.history.expanded
                        let previewExpanded = store.chatPreviewExpanded
                        let findQuery = chat.find.open ? chat.find.query : ""
                        let currentMatch = chat.find.open ? chat.find.current : nil
                        let agentsLive = chat.agentsLive(unit)
                        ForEach(chat.history.rows(revealing: chat.revealed, openAll: previewExpanded)) { row in
                            Group {
                                switch row.content {
                                case .run(let run, let open):
                                    ToolRunRow(run: run, open: open, live: agentsLive) { toggle(run.id, proxy) }.equatable()
                                case .event(let item):
                                    ChatEventRow(item: item, expanded: expanded.contains(item.id) != (previewExpanded && item.event.tool?.category == "edit"), findQuery: findQuery, currentMatch: currentMatch?.event == item.id ? currentMatch : nil, agentsLive: agentsLive, onToggle: { toggle(item.id, proxy) }) {
                                        Task { await chat.full(item, target: term, store: store) }
                                    }.equatable()
                                }
                            }.padding(.bottom, Space.scaled(CGFloat(row.gap)))
                        }
                        if let notice = chat.interruptNotice {
                            ChatEventRow(item: ChatItem(TranscriptEvent(id: "interrupt-notice", kind: "notice", text: notice))).padding(.bottom, 12).id("interrupt-notice")
                        }
                        if let starting {
                            PendingInputRow(text: starting.text, attachments: [], label: launchGrace ? "Starting…" : "Awaiting confirmation").padding(.bottom, Space.x16)
                        }
                        ForEach(queue.inputs) { input in
                            PendingMessage(term: term, unit: unit, chat: chat, input: input, queue: queue).padding(.bottom, Space.x16)
                        }
                    }
                    .environment(chat.find)
                    .scrollTargetLayout()
                    .frame(maxWidth: 720, alignment: .leading)
                    .padding(.horizontal, 28).padding(.top, 28).padding(.bottom, 12)
                    .frame(maxWidth: .infinity)
                    .id(Self.transcriptID)
                }
                .frame(minHeight: transcriptFloor, maxHeight: .infinity)
                .clipped()
                .padding(.top, 1)
                .id(ObjectIdentifier(chat.history))
                .onScrollTargetVisibilityChange(idType: String.self, threshold: 0.01) { [history = chat.history] ids in
                    if history.browsing, let first = ids.first { history.scrollAnchor = first }
                }
                .onScrollTargetVisibilityChange(idType: String.self, threshold: 0.000_001) { ids in scroll.visibleRows = ids }
                .onChange(of: ObjectIdentifier(chat.history), initial: true) { [anchor = chat.history.scrollAnchor] _, _ in
                    scroll.reset()
                    disclosure.cancel()
                    if chat.history.browsing, let anchor { show(anchor, proxy) }
                    else { follow(proxy) }
                }
                .onDisappear { scroll.reset(); disclosure.cancel() }
                .onScrollPhaseChange { _, phase, context in
                    scroll.phase(phase, at: ChatScrollRegion(context.geometry), history: chat.history, context: chat.contextSession != nil, page: { page(proxy) })
                }
                .onScrollGeometryChange(for: ChatExtent.self) { ChatExtent(measuring: $0) } action: { _, extent in
                    scroll.extent = extent
                    scroll.moved(to: extent.region, history: chat.history, page: { page(proxy) })
                }
                .onGeometryChange(for: CGSize.self) { $0.size } action: { size in
                    if size.width > 0, size.height > 0 { follow(proxy) }
                }
                .onChange(of: queue.inputs) { _, _ in follow(proxy) }
                .onChange(of: chat.interruptNotice) { _, _ in follow(proxy) }
                .background {
                    ChatRevisionObserver(history: chat.history) {
                        chat.observeInputs(target: term)
                        let prior = chat.revealed
                        chat.find.update(chat.history.items)
                        if let anchor = chat.contextAnchor {
                            chat.contextAnchor = nil
                            scroll.show(anchor, in: chat, proxy, find: chat.find)
                        } else if store.mock, let anchor = store.chatPreviewAnchor {
                            chat.history.browse()
                            show(anchor, proxy)
                        } else if let prior, let match = chat.revealed, match != prior, chat.history.browsing,
                                  scroll.visibleRows.contains(where: { $0 == prior || chat.rowID($0) != $0 }) {
                            scroll.show(match, in: chat, proxy, find: chat.find)
                        } else { follow(proxy) }
                    }
                }
                .onChange(of: chat.revealed) { old, new in
                    guard new == nil, let old, chat.history.folds(old) else { return }
                    if chat.history.browsing { show(chat.history.scrollAnchor ?? old, proxy) } else { follow(proxy) }
                }
                .onChange(of: chat.find.revision) { _, _ in
                    if let match = chat.find.current {
                        chat.history.browse()
                        scroll.show(match.event, in: chat, proxy, find: chat.find)
                    }
                }
                .onReceive(NotificationCenter.default.publisher(for: .airshipChatAction)) { note in
                    guard let id = note.object as? ShortcutID else { return }
                    if id == .chatEarlier { page(proxy) }
                    if id == .chatLatest { latest(proxy) }
                    if id == .toolToggle, let selected = chat.selectedToolID {
                        let row = chat.history.summaryID(selected) ?? chat.rowID(selected)
                        if ToolRun.names(row) { chat.selectedToolID = row }
                        toggle(row, proxy)
                    }
                }
                .overlay(alignment: .bottom) {
                    if chat.history.browsing && chat.contextSession == nil {
                        AButton("Jump to latest" + (chat.history.pending > 0 ? " · \(chat.history.pending)" : ""), kind: .secondary, size: .sm, help: Shortcuts.help("Jump to latest", .chatLatest)) { latest(proxy) }
                            .padding(.bottom, 8)
                    }
                }
                if chat.contextSession == nil {
                    if store.canCompose(term) {
                        dock(promptCap: promptCap, popupLimit: max(80, min(300, viewportHeight - promptHeight - 120)))
                            .layoutPriority(1)
                    } else { readOnlyFooter.background(P.canvas) }
                }
            }
            .frame(maxWidth: .infinity, minHeight: 0, maxHeight: .infinity, alignment: .bottom)
        }
        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { measured in
            if measured > 0, let height = ChatLayout.heightChange(from: viewportHeight, to: measured) {
                viewportHeight = height
            }
        }
        .background(P.canvas)
        .clipped()
        .accessibilityLabel("Conversation with \(store.displayTitle(term))")
        .task(id: commandIdentity + "|\(slashRequested)|\(store.canCompose(term))") {
            commands.invalidate(commandIdentity)
            if store.canCompose(term) && slashRequested { await commands.load(term, identity: commandIdentity, store: store) }
        }
        .task(id: starting?.deadline) {
            guard let deadline = starting?.deadline else { return }
            do { try await Task.sleep(until: deadline, clock: .continuous) } catch { return }
            expiredLaunch = deadline
        }
        .onChange(of: unit?.session_id) { _, _ in chat.selectDraft(term, store: store) }
        .onChange(of: commands.selected) { _, _ in chat.persistDraft() }
        .onChange(of: commands.dismissed) { _, _ in chat.persistDraft() }
    }
    @State private var expiredLaunch: ContinuousClock.Instant?
    private var starting: LaunchPrompt? { chat.startingPrompt(unit) }
    private var blocked: String? { store.activityForDisplay(term.host, term.target)?.blocked ?? unit?.blocked?.kind }
    private var launchGrace: Bool {
        guard let starting, !chat.ended, chat.failure == nil, starting.deadline != expiredLaunch else { return false }
        return starting.inGracePeriod(activity: activity, blocked: blocked, now: .now)
    }
    private var inlineFailure: Bool {
        guard let last = chat.inputs.last, last.failure != nil else { return false }
        return chat.queueProjection(unit).inputs.contains { $0.id == last.id }
    }
    private func show(_ id: String, _ proxy: ScrollViewProxy) {
        scroll.show(id, in: chat, proxy)
    }
    private func follow(_ proxy: ScrollViewProxy) {
        scroll.follow(Self.transcriptID, in: chat, proxy, while: { disclosure.follows(chat.history) }) {
            chat.queueProjection(unit).inputs.last?.id ?? (chat.interruptNotice == nil ? chat.rows.last?.id : "interrupt-notice")
        }
    }
    private func latest(_ proxy: ScrollViewProxy) {
        disclosure.cancel()
        Task {
            await chat.latest(term, store: store)
            follow(proxy)
        }
    }
    private func page(_ proxy: ScrollViewProxy) {
        guard !chat.paging, chat.history.canPage else { return }
        let history = chat.history
        let anchor = history.scrollAnchor ?? history.items.first?.id
        Task {
            guard chat.history === history, await chat.earlier(term, store: store),
                  chat.history === history, history.browsing else { return }
            let retained = history.items.contains { $0.id == anchor.map(ToolRun.event) }
            if let target = retained ? anchor : history.items.first?.id { show(target, proxy) }
        }
    }
    private func toggle(_ id: String, _ proxy: ScrollViewProxy) {
        let offscreen = ToolRun.names(id) ? !scroll.visibleRows.contains(id)
            : scroll.region != .top && chat.revealed != id && chat.rows.first { scroll.visibleRows.contains($0.id) }?.id == id
        disclosure.toggle(id, chat: chat, scroll: scroll)
        if offscreen, !chat.history.disclosure(id).open { show(id, proxy) }
    }
    @ViewBuilder private var notices: some View {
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
            ErrorBlock(message: failure.sentence("Could not interrupt turn"), hint: failure.error?.hint ?? "Open Terminal to check the current turn.", command: "airship " + Shell.join(CLIArgs.full(["interrupt", term.target], host: term.host)))
        }
        if let failure = chat.queueFailure {
            ChatQueueFailure(failure: failure, target: term, chat: chat, store: store)
        }
        if let failure = chat.sendFailure, !inlineFailure {
            let input = chat.inputToInspect
            let args = chat.sendUncertain ? chat.inspectionArguments(for: input, target: term, store: store) : chat.failedSendCommand
            ErrorBlock(message: failure.sentence("Message was not sent"), hint: failure.sendHint(uncertain: chat.sendUncertain), command: "airship " + Shell.join(CLIArgs.full(args, host: term.host)))
            if chat.sendUncertain {
                if let input {
                    AButton("Check delivery", kind: .quiet, size: .sm, loading: chat.inspecting) { Task { await chat.inspectInput(input, target: term, store: store) } }.disabled(chat.inspecting)
                }
                AButton("Check Terminal", kind: .link, size: .sm) { store.terminalModes[term.id] = true }
            }
        }
        if let failure = chat.attachmentFailure {
            ErrorBlock(message: failure.sentence("Attachment failed"), hint: failure.error?.hint,
                       command: "airship " + Shell.join(CLIArgs.full(chat.attachmentCommand, host: term.host)))
        }
        if chat.failure == nil && (chat.awaitingFirstTranscript || (starting != nil && chat.unavailable == nil)) {
            HStack {
                if !launchGrace { Text("Waiting for conversation history").textStyle(.caption).foregroundStyle(P.text3) }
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
            if chat.unavailable != nil || chat.failure != nil || chat.ended {
                AButton("Reload conversation", size: .sm) { Task { await chat.open(term, store: store) } }
            }
            if let failure = chat.queueFailure { ChatQueueFailure(failure: failure, target: term, chat: chat, store: store) }
            ChatQueue(target: term, unit: unit, chat: chat)
            ComposerNotice(term: term)
        }.padding(.horizontal, Space.x24).padding(.vertical, Space.x12)
    }

    private var working: Bool { ["working", "starting", "refreshing"].contains(activity ?? "") }
    private func dock(promptCap: CGFloat, popupLimit: CGFloat) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            ComposerNotice(term: term)
            FileTransferFeedback(target: term)
            if !proposals.isEmpty || unit?.blocked?.kind == "limit" || chat.dialog != nil || chat.dialogFailure != nil || (chat.sendFailure != nil && !inlineFailure) || chat.interruptFailure != nil || chat.queueFailure != nil || chat.attachmentFailure != nil || chat.unavailable != nil || starting != nil || chat.failure != nil || chat.ended || (slashRequested && !slashOpen && commands.failure != nil) {
                let content = VStack(alignment: .leading, spacing: 12) { notices }.padding(3)
                ViewThatFits(in: .vertical) {
                    content
                    ScrollView { content }
                }
            }
            if blocked != nil || (!launchGrace && ActivityPresentation.active(activity)) {
                TurnActivityLine(activity: activity, blocked: blocked, started: store.activityForDisplay(term.host, term.target)?.turnStart, toolCalls: chat.history.turnToolCalls,
                                 outputTokens: chat.history.turnOutputTokens, context: TurnFigures.context(unit?.ctx_tokens, of: unit?.ctx_window))
            }
            ChatQueue(target: term, unit: unit, chat: chat)
            VStack(spacing: 0) {
                if !slashOpen, let row = ComposerMatch.command(chat.draft, in: commands.rows), row.behavior == "unsupported" {
                    Text(row.description.isEmpty ? "This command is unavailable in Chat." : row.description)
                        .textStyle(.caption).foregroundStyle(P.text2).padding(.top, Space.x8)
                }
                ComposerAttachments(chat: chat, support: unit?.attachment_support)
                ChatPrompt(text: $chat.draft, autofocus: ShellState.shared.terminalAutofocus, enabled: true, onSend: { chat.send(term, store: store) }, drops: store.fileDrops, onFocusChange: { composerFocused = $0 }, argumentHint: commandHint, onCommandKey: commandKey, maximumHeight: promptCap)
                    .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { promptHeight = $0 }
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
                    .alignmentGuide(.top) { $0[.bottom] + 8 }.zIndex(10)
                }
            }
        }
        .frame(maxWidth: 720).padding(.horizontal, 24).padding(.top, 10).padding(.bottom, 12)
        .frame(maxWidth: .infinity).background(P.canvas)
    }
    private func completeCommand(_ row: ComposerCommand) {
        guard commands.isReady(for: commandIdentity), row.behavior != "unsupported" else { return }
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
            guard commands.isReady(for: commandIdentity),
                  let row = ComposerMatch.completion(slashMatches, selected: commands.selected) else { return false }
            completeCommand(row)
            return true
        }
        return false
    }
}
struct ChatEventRow: View, Equatable {
    @Environment(AirshipStore.self) private var store
    @FocusState private var toolFocused: Bool
    let item: ChatItem
    var expanded = false
    var findQuery = ""
    var currentMatch: FeedMatch?
    var agentsLive = true
    var onToggle: () -> Void = {}
    var onFull: () -> Void = {}
    init(item: ChatItem, expanded: Bool = false, findQuery: String = "", currentMatch: FeedMatch? = nil, agentsLive: Bool = true, onToggle: @escaping () -> Void = {}, onFull: @escaping () -> Void = {}) {
        self.item = item; self.expanded = expanded; self.agentsLive = agentsLive
        self.findQuery = findQuery; self.currentMatch = currentMatch
        self.onToggle = onToggle; self.onFull = onFull
    }
    static func == (lhs: Self, rhs: Self) -> Bool { lhs.item == rhs.item && lhs.expanded == rhs.expanded && lhs.agentsLive == rhs.agentsLive && lhs.findQuery == rhs.findQuery && lhs.currentMatch == rhs.currentMatch }
    private var open: Bool { expanded || currentMatch != nil }
    private var text: String { item.event.text ?? "" }
    private func markdown(_ tone: String = "text") -> some View {
        MessageText(content: .markdown(item.markdown, MarkdownStyle(tone: tone)), query: findQuery, active: currentMatch)
    }
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            switch item.event.kind {
            case "user":
                UserBubble(text: text, query: findQuery, active: currentMatch) {
                    if let attachments = item.event.attachments, !attachments.isEmpty { SentAttachments(items: attachments) }
                }
            case "thinking":
                ProgressNoteRow(item: item, expanded: expanded, query: findQuery, active: currentMatch, onToggle: onToggle)
            case "tool": tool
            case "notice" where isLongNotice:
                longNotice
            case "notice":
                HStack(spacing: 12) {
                    Rectangle().fill(P.border).frame(height: 1)
                    Text(FindText.highlighted(item.event.text ?? "Session updated", query: findQuery, current: currentMatch?.range)).textStyle(.caption).foregroundStyle(P.text3).fixedSize(horizontal: false, vertical: true)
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
    private var toolTitle: String { item.event.toolTitle }
    private var tool: some View {
        let state = item.event.tool?.state(live: agentsLive), progress = item.event.tool?.progressLine
        return VStack(alignment: .leading, spacing: 0) {
            Button { store.chat.selectedToolID = item.id; onToggle() } label: {
                VStack(alignment: .leading, spacing: 0) {
                    HStack(spacing: 10) {
                        Image(systemName: toolGlyph).font(.appSystem(size: 12)).foregroundStyle(P.text3).frame(width: 16)
                        Text(FindText.highlighted(toolTitle, query: findQuery, current: currentMatch?.inField(.title)?.range)).font(.appSystem(size: 12, design: .monospaced)).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle)
                        Spacer(minLength: 4)
                        if state == "running" { ASpinner(size: 10, color: P.text3) }
                        if state != "ok" {
                            Text(toolStatus).textStyle(.caption).foregroundStyle(state == "error" ? P.badFg : P.text3)
                        }
                        GlyphView(glyph: open ? .chevronDown : .chevronRight, size: .sm, color: P.text3)
                    }.padding(.horizontal, 12).frame(height: Space.scaled(32))
                    if let progress {
                        Text(progress).font(.appSystem(size: 11, design: .monospaced)).monospacedDigit().foregroundStyle(P.text3)
                            .lineLimit(1).truncationMode(.middle).padding(.leading, 38).padding(.trailing, 12).padding(.bottom, 8)
                    }
                }.contentShape(Rectangle())
            }.buttonStyle(AChatToolStyle()).accessibilityLabel(["\(item.event.tool?.title ?? "Tool") · \(toolStatus)", progress].compactMap { $0 }.joined(separator: " · ")).accessibilityValue(open ? "Expanded" : "Collapsed")
            .focused($toolFocused).focusEffectDisabled().focusRing(toolFocused)
            .help(Shortcuts.help(toolTitle + "; Space when focused", .toolToggle))
            .onChange(of: toolFocused) { _, focused in
                ShellState.shared.chatToolFocused = focused
                if focused { store.chat.selectedToolID = item.id }
            }
            .onDisappear { if toolFocused { ShellState.shared.chatToolFocused = false } }
            if open {
                VStack(alignment: .leading, spacing: 0) {
                    if let input = item.event.displayedInput {
                        Text(input.label).textStyle(.caption).foregroundStyle(P.text3)
                            .padding(.horizontal, 12).padding(.top, 8)
                        detail(.input, MessageRender.plain(input.text, size: 11, mono: true, tone: "text2"),
                               scroll: ToolDetail.needsScroll(input.text))
                    }
                    if !item.diff.isEmpty {
                        detail(.diff, MessageRender.diff(item.diff, source: item.event.tool?.result?.diff ?? ""), scroll: item.diff.count > ToolDetail.lineLimit)
                    }
                    if let output = item.event.tool?.result?.text, !output.isEmpty {
                        detail(.output, MessageRender.plain(output, size: 11, mono: true, tone: "text2"), scroll: ToolDetail.needsScroll(output))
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
    @ViewBuilder private func detail(_ field: FeedMatch.Field, _ content: NSAttributedString, scroll: Bool) -> some View {
        let body = MessageText(content: .attributed(content), query: findQuery, active: currentMatch?.inField(field)).padding(12)
        if scroll { ScrollView(.vertical) { body }.frame(height: Space.scaled(360)) } else { body }
    }
    private var toolStatus: String { item.event.tool?.statusLabel(live: agentsLive) ?? "Tool" }
    private var toolGlyph: String { item.event.tool?.glyph ?? "wrench" }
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
