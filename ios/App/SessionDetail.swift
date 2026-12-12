import AirshipMobileCore
import SwiftUI

@MainActor
struct SessionDetail: View {
    let store: MobileStore
    @State private var inspection: Inspection?
    let target: UnitReference
    @State private var sessionReview: SessionReview?
    @State private var finding = false
    @State private var find = MessageFind()
    @State private var detail: SessionDetailState
    @State private var position = ScrollPosition(idType: String.self)
    private var outputOwner: UUID { detail.owner }

    init(store: MobileStore, target: UnitReference) {
        self.store = store
        self.target = target
        _detail = State(initialValue: SessionDetailState(store: store, target: target))
    }

    @FocusState private var composing: Bool
    @Environment(\.dynamicTypeSize) private var typeSize

    private var unit: UnitStatus? { store.unit(target) }
    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                VStack(alignment: .leading, spacing: 8) {
                    Text(target.host).font(.subheadline).foregroundStyle(MobilePalette.secondary)
                    if let unit {
                        ActivityLabel(unit: unit)
                        if let source = store.conversation(for: target) {
                            Button("Inspect session", systemImage: "info.circle") {
                                inspection = Inspection(store: store, host: target.host, session: source)
                            }
                        }
                        PermissionLabel(permissions: unit.permissions ?? store.host(target.host)?.permissions)
                        if let blocked = unit.blocked {
                            Text(blocked.title).font(.headline).accessibilityAddTraits(.isHeader)
                            if let text = blocked.text, !text.isEmpty { Text(text).textSelection(.enabled) }
                            if store.canReviewDialog(target) {
                                Button("Review dialog") { store.reviewDialog(target, owner: outputOwner) }
                                    .buttonStyle(.bordered).disabled(!store.maySubmit(.dialog(target)))
                            } else {
                                Text(blocked.guidance).font(.subheadline).foregroundStyle(MobilePalette.warning)
                            }
                        }
                    } else {
                        Text("Session no longer listed").foregroundStyle(MobilePalette.warning)
                    }
                    if store.host(target.host)?.acceptsWrites != true {
                        Text("Host unavailable · last known output").font(.subheadline).foregroundStyle(MobilePalette.warning)
                    }
                }
                WriteFeedback(store: store, key: .dialog(target))
                WriteFeedback(store: store, key: .session(target))
                if let source = store.conversation(for: target), let unit, unit.runtime != nil {
                    Text(unit.settingsSummary).font(.subheadline)
                    SettingsButton(store: store, source: source, owner: outputOwner)
                    WriteFeedback(store: store, key: .settings(target))
                }
                DraftRecovery(store: store, destination: store.conversation(for: target))
                if typeSize.isAccessibilitySize { composer }
                ServerQueue(store: store, target: target).id(target)
                if unit?.isCommand == true {
                    Text("Inspect session for the command result. Logs stay on Mac.").foregroundStyle(MobilePalette.secondary)
                } else if let timeline = detail.timeline {
                    ChatTimeline(detail: detail, timeline: timeline)
                } else {
                    Text("Recent output").font(.headline).accessibilityAddTraits(.isHeader)
                    if let issue = detail.issue { IssueView(issue: issue) }
                    if let output = store.outputs[target] {
                        if let lines = output.lines, !lines.isEmpty {
                            OutputLines(lines: lines, finding: finding)
                                .font(.system(.body, design: .monospaced))
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(16)
                                .background(MobilePalette.inset, in: RoundedRectangle(cornerRadius: 12))
                        } else { Text("No recent output").foregroundStyle(MobilePalette.secondary) }
                        if let captured = output.captured_at {
                            (Text("Captured ") + Text(Date(timeIntervalSince1970: captured), style: .relative))
                                .font(.caption).monospacedDigit().foregroundStyle(MobilePalette.secondary)
                        }
                    } else if store.loadingOutputs.contains(target) {
                        BusyLabel(text: "Loading output…")
                    } else if store.outputErrors[target] == nil {
                        Text("No recent output").foregroundStyle(MobilePalette.secondary)
                    }
                }
            }
            .padding(20)
            .frame(maxWidth: 820, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
        .scrollPosition($position)
        .safeAreaInset(edge: .top) {
            if finding {
                MessageFindBar(find: $find, position: $position, detail: detail, lines: store.outputs[target]?.lines) {
                    find = MessageFind()
                    finding = false
                }
            }
        }
        .onChange(of: detail.timeline?.positionRevision, initial: true) { _, _ in
            switch detail.position {
            case .message(let id): position.scrollTo(id: id, anchor: .top)
            case .latest: position.scrollTo(edge: .bottom)
            case nil: detail.visible(nil)
            }
        }
        .onScrollTargetVisibilityChange(idType: String.self, threshold: 0.01) { ids in
            detail.visible(ids.first)
        }
        .onScrollGeometryChange(for: Bool.self) { geometry in
            geometry.contentSize.height - geometry.visibleRect.maxY < 44
        } action: { _, bottom in
            detail.proximity(atBottom: bottom)
        }
        .onScrollPhaseChange { _, phase in
            if phase == .interacting || phase == .decelerating { detail.beginScroll() }
            if phase == .idle { Task { await detail.endScroll() } }
        }
        .scrollDismissesKeyboard(.interactively)
        .background(MobilePalette.canvas)
        .navigationTitle(unit?.visibleTitle ?? target.unit)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if store.capabilities.contains(.search) {
                ToolbarItem(placement: .topBarTrailing) { MessageSearchButton(store: store).labelStyle(.iconOnly) }
            }
            ToolbarItem(placement: .topBarTrailing) {
                Menu("Session view", systemImage: "ellipsis.circle") {
                    SessionButtons(store: store, target: target, review: $sessionReview)
                    Button("Find messages", systemImage: "magnifyingglass") { finding = true }
                    if detail.supportsChat {
                        Button(detail.timeline == nil ? "Chat" : "Recent output") { detail.switchMode() }
                    }
                    if let text = detail.lastReply { CopyChatText(label: "Copy last reply", text: text) }
                    Button("Refresh", systemImage: "arrow.clockwise") { Task { await detail.refresh() } }
                        .disabled(detail.loading || !detail.available)
                }
            }
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            VStack(spacing: 0) {
                if let label = detail.latestLabel {
                    Button(label, systemImage: "arrow.down") { Task { await detail.latest() } }
                        .buttonStyle(.borderedProminent).disabled(!detail.available || detail.loading)
                }
                if !typeSize.isAccessibilitySize { composer }
            }
        }
        .sheet(isPresented: Binding(
            get: { store.dialog?.owner == outputOwner },
            set: { if !$0, store.dialog?.owner == outputOwner { store.dismissDialog() } }
        )) {
            NavigationStack {
                if let review = store.dialog, review.owner == outputOwner {
                    dialogSheet(review)
                }
            }
        }
        .sheet(item: $sessionReview) { SessionConfirmation(store: store, review: $0) }
        .sheet(item: $inspection) { InspectionSheet(inspection: $0) }
        .onAppear { detail.open() }
        .onDisappear { detail.close() }
        .refreshable { await detail.refresh() }
    }

    private func dialogSheet(_ review: DialogReview) -> some View {
        let sending = store.writeStates[.dialog(target)] == .sending
        return List {
            Section {
                Text("\(target.host) · \(unit?.visibleTitle ?? target.unit)").font(.subheadline)
                if let notice = review.notice {
                    Text(notice)
                } else if let text = review.text {
                    if review.changed {
                        Text("The dialog changed. Review the new choices.").foregroundStyle(MobilePalette.warning)
                    }
                    Text(text).font(.headline).textSelection(.enabled)
                    if let context = review.context, !context.isEmpty {
                        DisclosureGroup("Screen context") {
                            Text(context).font(.body.monospaced()).textSelection(.enabled)
                        }
                    }
                } else { BusyLabel(text: "Loading dialog…") }
            }
            if sending {
                BusyLabel(text: "Sending choice…")
            } else if review.text != nil {
                Section(review.canReply ? "Choose one option" : "Review only · Answer on the computer") {
                    ForEach(review.options) { option in
                        if review.canReply && option.allowed {
                            Button { store.selectDialogOption(option) } label: {
                                Label("\(option.index). \(option.label)", systemImage: review.selection == option ? "checkmark.circle.fill" : "circle")
                                    .multilineTextAlignment(.leading).frame(minHeight: 44)
                            }
                            .accessibilityAddTraits(review.selection == option ? .isSelected : [])
                        } else {
                            Text("\(option.index). \(option.label)\nChoose on the computer").foregroundStyle(.secondary)
                        }
                    }
                }
                if let choice = review.selection {
                    Section("Review your choice") {
                        Text("\(choice.index). \(choice.label)")
                        if review.permission {
                            Text("Confirm only if you understand the requested operation. An approval lets it run now.")
                        }
                        Button(review.permission ? "Confirm permission choice" : "Confirm answer") {
                            Task { await store.confirmDialogOption(choice) }
                        }
                    }
                }
            }
        }
        .navigationTitle("Runtime dialog").navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .cancellationAction) { Button("Done") { store.dismissDialog() } }
            ToolbarItem(placement: .topBarTrailing) {
                Button("Refresh dialog", systemImage: "arrow.clockwise") {
                    store.reviewDialog(target, owner: outputOwner)
                }.disabled(sending)
            }
        }
    }

    @ViewBuilder private var composer: some View {
        WriteFeedback(store: store, key: .interrupt(target))
        if let conversation = store.conversation(for: target) {
            switch store.composerMode(for: conversation) {
            case .readOnly(let reason):
                Text(reason).font(.subheadline).padding()
            case .takeoverRequired:
                VStack {
                    WriteFeedback(store: store, key: .send(conversation))
                    Text("This session is managed by automation. Take over to write a message.")
                    Button("Take over") { store.takeOver(conversation) }
                        .buttonStyle(.bordered)
                        .disabled(!store.canTakeOver(conversation))
                }.padding()
            case .editable:
                editor(conversation).id(conversation)
            }
        }
    }

    private func editor(_ conversation: ConversationReference) -> some View {
        let key = WriteKey.send(conversation)
        return VStack(alignment: .leading, spacing: 8) {
            Divider()
            MessageInput(store: store, source: conversation, owner: outputOwner, composing: $composing)
                .disabled(store.writeStates[key] == .sending)
            WriteFeedback(store: store, key: key)
            if !store.canSend(target) {
                Text(store.phase == .online ? "Sending unavailable for this session" : "Sending paused")
                    .font(.caption).foregroundStyle(MobilePalette.secondary)
            }
            Button {
                let text = store.draft(for: key), generation = store.generation
                Task {
                    guard store.generation == generation else { return }
                    if await store.send(to: conversation, text: text), store.generation == generation,
                       store.isSelected(conversation, owner: outputOwner) {
                        if store.draft(for: key).isEmpty { composing = false }
                        await detail.refresh()
                    }
                }
            } label: {
                Text("Send").frame(maxWidth: .infinity, minHeight: 44)
            }
            .buttonStyle(.borderedProminent)
            .foregroundStyle(MobilePalette.onAccent)
            .disabled(!store.canSubmit(conversation))
            .accessibilityHint("Queues the message when the session is busy.")
        }
        .padding(.horizontal, 16).padding(.bottom, 8)
        .frame(maxWidth: 820)
        .background(MobilePalette.surface)
    }
}

@MainActor
struct DraftRecovery: View {
    let store: MobileStore
    let destination: ConversationReference?
    @State private var showing = false

    var body: some View {
        let drafts = store.recoverableDrafts
        if !drafts.isEmpty {
            Button("Recover drafts (\(drafts.count))", systemImage: "doc.text") { showing = true }
                .sheet(isPresented: $showing) {
                    NavigationStack {
                        List {
                            Text("Drafts stay in memory until you disconnect. Open an empty composer on the same host to restore one. Review it before sending.")
                            ForEach(drafts, id: \.self) { source in
                                Section(source.label) {
                                    Text(store.draft(for: .send(source))).textSelection(.enabled)
                                    WriteFeedback(store: store, key: .send(source))
                                    if let destination {
                                        Button("Restore to \(destination.label)") {
                                            if store.recover(source, into: destination) { showing = false }
                                        }.disabled(!store.canRecover(source, into: destination))
                                    }
                                    Button("Discard", role: .destructive) {
                                        store.discard(source)
                                        if store.recoverableDrafts.isEmpty { showing = false }
                                    }.disabled(!store.canDiscard(source))
                                }
                            }
                        }
                        .navigationTitle("Recover drafts")
                        .toolbar {
                            ToolbarItem(placement: .confirmationAction) {
                                Button("Done") { showing = false }
                            }
                        }
                    }
                }
        }
    }
}

@MainActor
private struct ServerQueue: View {
    let store: MobileStore
    let target: UnitReference
    @State private var expanded = false
    @State private var editing: QueueRow?
    @State private var replacement = ""
    @State private var saving = false
    @State private var removal: QueueRow?
    @State private var confirming = false

    var body: some View {
        let rows = store.queue(for: target)
        VStack(alignment: .leading, spacing: 10) {
            if !rows.isEmpty {
                DisclosureGroup("Server queue (\(rows.count))", isExpanded: $expanded) {
                    ForEach(rows) { row in
                        Divider()
                        VStack(alignment: .leading, spacing: 6) {
                            Text(row.label).font(.subheadline.bold())
                            if row.hasAttachments { Label("Includes attachments", systemImage: "paperclip") }
                            Text(row.text).textSelection(.enabled)
                            if row.canEdit || row.canRemove {
                                Menu("Actions", systemImage: "ellipsis.circle") {
                                    Button("Edit", systemImage: "pencil") {
                                        replacement = row.text
                                        editing = row
                                        expanded = false
                                    }.disabled(!row.canEdit)
                                    Button("Move earlier", systemImage: "arrow.up") {
                                        Task { await store.changeQueue(row, .earlier) }
                                    }.disabled(!row.canMoveEarlier)
                                    Button("Move later", systemImage: "arrow.down") {
                                        Task { await store.changeQueue(row, .later) }
                                    }.disabled(!row.canMoveLater)
                                    Button(row.uncertain ? "Dismiss" : "Cancel message", role: .destructive) {
                                        removal = row
                                        confirming = true
                                    }
                                }
                                .frame(minHeight: 44)
                                .accessibilityLabel("Actions for queued message \(row.index + 1)")
                                .disabled(editing != nil)
                            }
                        }.frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            }
            if let row = editing {
                TextField("Edit queued message", text: $replacement, axis: .vertical)
                    .lineLimit(2...6).textFieldStyle(.roundedBorder).disabled(saving)
                if !store.isCurrent(row) {
                    Text("Queue changed. Copy any edits you need, then reopen the message.")
                }
                HStack {
                    Button("Cancel edit") { editing = nil; replacement = ""; expanded = true }
                    Button("Save") {
                        saving = true
                        let text = replacement
                        Task {
                            defer { saving = false }
                            if await store.changeQueue(row, .edit(text)) {
                                editing = nil
                                replacement = ""
                                expanded = true
                            }
                        }
                    }.disabled(!store.canSave(row, text: replacement))
                }.buttonStyle(.bordered).disabled(saving || store.isWriting)
            }
            WriteFeedback(store: store, key: .queue(target))
        }
        .confirmationDialog(removal?.uncertain == true ? "Stop checking delivery?" : "Cancel queued message?",
                            isPresented: $confirming, titleVisibility: .visible, presenting: removal) { row in
            Button(row.uncertain ? "Dismiss" : "Cancel message", role: .destructive) {
                Task { await store.changeQueue(row, .cancel, confirmed: true) }
            }
            Button("Keep", role: .cancel) {}
        } message: { row in
            Text(row.uncertain ? "This may already have been sent. Dismissing stops receipt checks." : row.text)
        }
    }
}

@MainActor
private struct SettingsButton: View {
    let store: MobileStore
    let source: ConversationReference
    let owner: UUID
    @State private var showing = false
    @State private var loading = false
    @State private var review: LiveReview?
    @State private var consent = false

    var body: some View {
        Button("Session settings", systemImage: "slider.horizontal.3") { showing = true }
            .disabled(!store.canEditSettings(source, owner: owner))
            .sheet(isPresented: $showing, onDismiss: {
                store.cancelSettings(owner: owner)
                consent = false
                review = nil
            }) {
                NavigationStack {
                    Form {
                        if loading { BusyLabel(text: "Loading choices…") }
                        else if let draft = store.settings, draft.source == source {
                            Text(store.unit(source.target)?.settingsSummary ?? "")
                            Text(draft.usage)
                            if let review {
                                Section("Review change") {
                                    Text(review.summary)
                                    if review.interrupts { Toggle("Allow interruption", isOn: $consent) }
                                    Button(review.interrupts ? "Confirm restart" : "Confirm when idle") {
                                        let accepted = consent
                                        Task {
                                            showing = false
                                            await store.confirm(review, allowInterruption: accepted)
                                        }
                                    }.disabled(store.isWriting || (review.interrupts && !consent))
                                }
                            } else { choices(draft) }
                        } else { Text("Settings unavailable or changed. Refresh and open again.") }
                    }
                    .navigationTitle("Session settings")
                    .toolbar {
                        ToolbarItem(placement: .cancellationAction) { Button("Cancel") { showing = false } }
                        if store.settings?.canWait == true {
                            ToolbarItem(placement: .confirmationAction) { Button("Wait for reset") { showing = false } }
                        }
                    }
                    .task {
                        loading = true
                        await store.loadSettings(source, owner: owner)
                        loading = false
                    }
                }
            }
    }

    @ViewBuilder private func choices(_ settings: LiveSettings) -> some View {
        @Bindable var draft = settings
        Section("Account") {
            Picker("Account", selection: $draft.account) {
                Text("Keep current").tag("")
                ForEach(draft.accounts, id: \.self) { Text($0).tag($0) }
            }
            if draft.accounts.isEmpty { Text("No compatible signed-in account available.") }
        }
        if draft.account.isEmpty {
            Section("Thread only") {
                Picker("Model", selection: $draft.picker.selection) {
                    Text("Keep current").tag(nil as ModelChoice?)
                    ForEach(draft.picker.choices, id: \.self) { Text($0.label).tag(Optional($0)) }
                }
                Picker("Effort", selection: $draft.picker.effort) {
                    Text("Keep current").tag("")
                    ForEach(draft.picker.efforts, id: \.self) { Text($0).tag($0) }
                }.disabled(draft.picker.efforts.isEmpty)
                if draft.supportsLimit {
                    TextField("Limit · 50000+ tokens or 1–95%", text: $draft.limit)
                        .keyboardType(.numbersAndPunctuation)
                }
                Picker("Apply", selection: $draft.immediate) {
                    Text("When idle").tag(false)
                    Text("Restart now").tag(true)
                }
            }
        }
        Button("Review change") { review = draft.review }.disabled(draft.review == nil)
    }
}

@MainActor
private struct MessageInput: View {
    let store: MobileStore
    let source: ConversationReference
    let owner: UUID
    @FocusState.Binding var composing: Bool
    @State private var selection: TextSelection?
    @State private var path = ""
    @State private var destination: DraftSelection?
    @State private var showingPath = false
    @State private var review: InterruptReview?
    @State private var issue: String?
    @ScaledMetric private var height: CGFloat = 80

    private var draft: Binding<String> {
        Binding(get: { store.draft(for: .send(source)) }, set: { text in
            guard MobileStore.validDraft(text) else { issue = "Use at most 16 KiB of text without null characters."; return }
            issue = nil
            store.setDraft(text, for: .send(source))
        })
    }

    private var insertion: DraftSelection {
        let text = draft.wrappedValue
        var range: NSRange?
        if let selection, case .selection(let indices) = selection.indices, indices.upperBound <= text.endIndex {
            range = NSRange(indices, in: text)
        }
        return store.selection(source, owner: owner, range: range)
    }

    private func insert(_ value: DraftInsertion, at location: DraftSelection) {
        do {
            selection = TextSelection(insertionPoint: try store.insert(value, at: location))
            issue = nil
            composing = true
        } catch { issue = error.localizedDescription }
    }

    var body: some View {
        let location = insertion
        let scope = store.commandScope(location)
        VStack(alignment: .leading, spacing: 6) {
            if let scope {
                switch store.commandState(scope) {
                case .loading: BusyLabel(text: "Loading commands…")
                case .stale: Button("Refresh commands") { Task { await store.loadCommands(scope) } }
                case .available:
                    let rows = store.suggestions(location)
                    if rows.isEmpty { Text("No matching commands").font(.caption) }
                    else {
                        ScrollView {
                            ForEach(rows) { row in
                                Button { insert(.command(row), at: location) } label: {
                                    VStack(alignment: .leading) {
                                        Text(row.label).bold()
                                        Text(row.description).font(.caption)
                                    }.frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                                }
                                .disabled(!row.insertable)
                                .accessibilityHint(row.insertable ? "Inserts into the draft." : "Use Terminal on the Mac.")
                            }
                        }.frame(maxHeight: 140)
                    }
                default: EmptyView()
                }
            }
            TextEditor(text: draft, selection: $selection)
                .frame(height: height).focused($composing)
                .accessibilityLabel("Message to \(source.target.unit)")
                .overlay(RoundedRectangle(cornerRadius: 8).stroke(.secondary))
            if let issue { Text(issue).font(.caption).foregroundStyle(MobilePalette.warning) }
            if store.requiresTerminal(draft.wrappedValue, for: source) {
                Text("Use Terminal on the Mac for this command.").font(.caption)
            }
            ViewThatFits(in: .horizontal) {
                HStack { actions(location) }
                VStack(alignment: .leading) { actions(location) }
            }
        }
        .task(id: scope) { if let scope { await store.loadCommands(scope) } }
        .alert("Insert path on \(source.target.host)", isPresented: $showingPath) {
            TextField("/folder/file", text: $path).textInputAutocapitalization(.never).autocorrectionDisabled()
            Button("Insert") { if let destination { insert(.path(path), at: destination) } }
            Button("Cancel", role: .cancel) {}
        } message: { Text("Only the host and path are inserted. No file is uploaded.") }
        .confirmationDialog("Interrupt this turn?", isPresented: Binding(
            get: { review != nil && review == store.interruptReview }, set: { if !$0 { review = nil } }
        ), titleVisibility: .visible, presenting: review) { item in
            Button("Interrupt turn", role: .destructive) { Task { await store.interrupt(item) } }
            Button("Cancel", role: .cancel) { store.cancelInterrupt(item) }
        } message: { item in Text("\(item.source.label)\nThe session stays open. Work in progress may be lost.") }
    }

    @ViewBuilder private func actions(_ location: DraftSelection) -> some View {
        PasteButton(payloadType: String.self) { values in
            if let text = values.first { insert(.paste(text), at: location) }
        }.accessibilityLabel("Paste plain text into draft")
        Button("Insert path") { path = ""; destination = location; showingPath = true }
            .frame(minHeight: 44)
        if store.canInterrupt(source, owner: owner) {
            Button("Interrupt", role: .destructive) {
                review = store.reviewInterrupt(source, owner: owner)
            }.frame(minHeight: 44)
        }
    }
}
