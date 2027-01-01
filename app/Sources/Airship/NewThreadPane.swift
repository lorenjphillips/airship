import SwiftUI
import AppKit

enum ThreadNote: Equatable {
    case preparing, command, upload
    case blocked(String), attachment(String), permissions(String)
    case launch(LaunchIssue)
}

extension AirshipStore {
    func threadNote(_ draft: ThreadDraft, highlighted: String? = nil) -> ThreadNote? {
        let host = draft.target.host
        if draft.preparingAttachments { return .preparing }
        if let highlighted { return .blocked(highlighted) }
        if machineRemoved(host), let removed = threadBlock(host) { return .blocked(removed + ". Choose another machine; the draft is kept.") }
        if !canMutate(host) { return .blocked("Not connected to " + label(host) + ". The draft is kept.") }
        if draft.lane == nil, let blocked = threadBlock(host) { return .blocked(blocked) }
        if let issue = LaunchResolver.issue(draft.target, snapshot: launchCatalog.snapshot) { return .launch(issue) }
        if let issue = draft.attachmentIssue { return .attachment(issue.message + ". " + issue.hint) }
        if draft.text.hasPrefix("/") { return .command }
        if !draft.attachments.isEmpty { return .upload }
        if let mode = permissions(host)?.mode, mode != "ask" { return .permissions(mode) }
        return nil
    }
}

struct NewThreadPane: View {
    @Environment(AirshipStore.self) private var store
    @Bindable var draft: ThreadDraft
    @State private var focused = false
    @State private var overflow = false
    @State private var roles = false
    @State private var highlight: String?
    @State private var resuming: String?

    private var canSend: Bool { draft.hasText && !draft.busy && !draft.preparingAttachments && store.canMutate(draft.target.host) && store.threadBlock(draft.target.host) == nil }
    private var starts: Bool { draft.busy || !draft.pendingText.isEmpty }

    var body: some View {
        GeometryReader { geometry in
            let wide = geometry.size.width >= Space.scaled(640)
            if !draft.pendingText.isEmpty {
                VStack(spacing: 0) {
                    ScrollView {
                        VStack(alignment: .leading, spacing: Space.x8) {
                            PendingInputRow(text: draft.pendingText, attachments: [], label: draft.pendingLabel)
                            if let failure = draft.failure { failureView(failure) }
                        }
                        .padding(.bottom, Space.x16)
                        .frame(maxWidth: 720).padding(.horizontal, 28).padding(.top, 28).padding(.bottom, 12)
                        .frame(maxWidth: .infinity)
                    }.defaultScrollAnchor(.bottom)
                    if draft.busy {
                        dock.disabled(true).frame(maxWidth: 720)
                            .padding(.horizontal, 24).padding(.top, 10).padding(.bottom, 12)
                    }
                }
            } else {
                composer(wide: wide, height: geometry.size.height)
            }
        }
        .background(P.canvas)
        .onChange(of: draft.text) { _, text in
            if !text.isEmpty { highlight = nil }
        }
    }

    private func composer(wide: Bool, height: CGFloat) -> some View {
        VStack(spacing: Space.x24) {
            if height >= Space.scaled(360) {
                Text("What should we work on?")
                    .font(.appSystem(size: wide ? 28 : 22, weight: .semibold)).tracking(Space.scaled(-0.4))
                    .foregroundStyle(P.text).multilineTextAlignment(.center).fixedSize(horizontal: false, vertical: true)
                    .accessibilityAddTraits(.isHeader)
                    .modifier(ComposerColumn(wide: wide))
            }
            dock.modifier(ComposerColumn(wide: wide)).layoutPriority(1)
            ScrollViewReader { proxy in
                ScrollView {
                    Group {
                        if starts { starting }
                        else if let failure = draft.failure { failureView(failure) }
                        else { NewThreadSuggestionList(target: draft.target, wide: wide, highlight: highlight, resuming: resuming, choose: choose) }
                    }
                    .modifier(ComposerColumn(wide: wide)).padding(.bottom, Space.x24)
                    .id(NewThreadSuggestionList.top)
                }
                .onChange(of: highlight) { _, id in
                    withAnimation(Motion.reduced ? nil : Motion.fast) {
                        if let id { proxy.scrollTo(id) } else { proxy.scrollTo(NewThreadSuggestionList.top, anchor: .top) }
                    }
                }
            }
        }
        .padding(.top, max(Space.x24, (height - Space.scaled(540)) / 2))
        .frame(height: height, alignment: .top)
    }

    private var starting: some View {
        HStack(spacing: Space.x6) {
            ASpinner(size: 10, color: P.text3)
            Text(draft.message.isEmpty ? "Starting…" : draft.message).textStyle(.caption).foregroundStyle(P.text3)
        }.accessibilityElement(children: .combine)
    }

    private func suggestionKey(_ event: NSEvent) -> Bool {
        guard !starts else { return false }
        let moves: [UInt16: SuggestionMove] = [125: .down, 126: .up, 123: .left, 124: .right]
        let move = moves[event.keyCode]
        guard highlight != nil || (move == .down && draft.text.isEmpty) else { return false }
        let (sessions, folders) = store.suggestions(for: draft.target)
        let rows = sessions + folders
        if let move {
            let next = NewThreadSuggestions.move(highlight, move, sessions: sessions, folders: folders)
            guard highlight != nil || next != nil else { return false }
            if next != highlight { announce(rows.first { $0.id == next }?.spoken ?? "Message") }
            highlight = next
            return true
        }
        if event.keyCode == 53 { highlight = nil; announce("Message"); return true }
        guard event.keyCode == 36 || event.keyCode == 76 else { return false }
        guard let item = rows.first(where: { $0.id == highlight }) else { highlight = nil; return true }
        choose(item)
        return true
    }

    private func choose(_ item: SuggestionItem) {
        if let reason = item.blocked { announce(reason); return }
        switch item.choice {
        case .session(let row): open(row)
        case .folder(let entry): use(entry)
        }
    }

    private func announce(_ text: String) {
        NSAccessibility.post(element: NSApp as Any, notification: .announcementRequested,
                             userInfo: [.announcement: text, .priority: NSAccessibilityPriorityLevel.medium.rawValue])
    }

    private var blockedHighlight: String? {
        guard let highlight else { return nil }
        let (sessions, folders) = store.suggestions(for: draft.target)
        return (sessions + folders).first { $0.id == highlight }?.blocked
    }

    private func open(_ row: SessionSuggestion) {
        guard let id = row.historyID else {
            highlight = nil
            ShellState.shared.activate(RowID.unit(host: row.host, name: row.name).key, store, focusTerminal: true)
            return
        }
        guard resuming == nil, store.canMutate(row.host) else { return }
        highlight = nil; resuming = row.id
        Task {
            let result = await store.action(["history", "resume", id], host: row.host)
            resuming = nil
            guard result.succeeded, store.pendingSession === draft, !draft.busy else { return }
            ShellState.shared.activate(RowID.unit(host: row.host, name: result.data?["unit"]?["name"]?.string ?? row.name).key, store, focusTerminal: true)
        }
    }

    private func use(_ entry: ProjectEntry) {
        highlight = nil
        store.editDraft(draft) { target in
            target.host = entry.host ?? target.host; target.cwd = entry.path ?? target.cwd; target.worktree = false
        }
        NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
    }

    private var dock: some View {
        VStack(alignment: .leading, spacing: Space.x8) {
            if draft.lane != nil { laneRow }
            VStack(spacing: 0) {
                if !draft.attachments.isEmpty { attachments }
                ChatPrompt(text: draft.pendingText.isEmpty ? $draft.text : .constant(""), autofocus: ShellState.shared.terminalAutofocus, enabled: !draft.busy, onSend: send, drops: store.fileDrops, onFocusChange: { focused = $0 }, onCommandKey: suggestionKey)
                    .padding(.horizontal, 14).padding(.top, 8)
                HStack(alignment: .bottom, spacing: 4) {
                    AIconButton("paperclip", size: .md, help: "Attach files; they upload when the thread starts") { chooseFiles() }
                        .disabled(draft.busy).padding(.leading, 10).padding(.bottom, 10)
                    ScrollView(.horizontal, showsIndicators: false) {
                        DraftComposerBar(draft: draft).padding(.vertical, Space.x2)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading).padding(.bottom, 10)
                    AIconButton("ellipsis", size: .md, help: "More ways to start") { overflow.toggle() }
                        .disabled(draft.busy).padding(.bottom, 10)
                        .popover(isPresented: $overflow, arrowEdge: .top) {
                            AFinder(placeholder: "Start options", width: Space.scaled(280), sections: { state in
                                [FinderSection(id: "more", items: FinderState.filter([
                                    FinderItem(id: "terminal", title: "Start in Terminal", detail: Shortcuts.key(.chatMode), icon: .symbol("terminal")),
                                    FinderItem(id: "lane", title: draft.lane == nil ? "Start as lane…" : "Start as thread", icon: .symbol("arrow.triangle.branch"),
                                               disabledReason: store.framework.laneRoles.isEmpty ? "No lane roles" : nil),
                                ], query: state.query))]
                            }, onSelect: { item, _ in
                                overflow = false
                                if item.id == "terminal" { Task { await store.launchDraft(draft, terminal: true) } }
                                else { draft.lane = draft.lane == nil ? LaneChoice(role: store.framework.laneRoles.first?.name ?? "") : nil }
                            }, onClose: { overflow = false })
                        }
                    AIconButton("arrow.up", size: .md, active: draft.hasText, help: Shortcuts.help("Start thread; Return (Shift Return for a newline)", .chatSend), action: send)
                        .disabled(!canSend).padding(.trailing, 10).padding(.bottom, 10)
                }
            }
            .background(P.surface, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
            .stroked(P.borderStrong, radius: 16)
            .focusRing(focused, radius: 16)
            if draft.pendingText.isEmpty { footnote }
        }
    }

    @ViewBuilder private var footnote: some View {
        Group {
            switch store.threadNote(draft, highlighted: blockedHighlight) {
            case .preparing:
                NewThreadNote(text: "Preparing attachments…")
            case .blocked(let text), .attachment(let text):
                NewThreadNote(text: text, warns: true)
            case .launch(let issue):
                NewThreadNote(text: issue.message, warns: true, action: issue == .signedOut || issue == .notInstalled ? "Accounts…" : nil) {
                    store.openAccounts(host: draft.target.host)
                }
            case .command:
                NewThreadNote(text: "Commands run once the thread exists; this text is kept as its first draft.")
            case .upload:
                NewThreadNote(text: "Files upload when the thread starts. Press Return again there to send.")
            case .permissions(let mode):
                NewThreadNote(text: PermissionMark.label(mode) + " on " + store.label(draft.target.host), warns: mode == "unattended")
                    .help(mode == "unattended" ? "Agents on this machine act without asking for permission" : "Permissions: " + PermissionMark.label(mode))
            case nil:
                EmptyView()
            }
        }
        .padding(.horizontal, 14)
    }

    private var attachments: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 4) {
                ForEach(draft.attachments, id: \.self) { url in
                    HStack(spacing: 4) {
                        Image(systemName: "doc").font(.system(size: 10)).foregroundStyle(P.text3)
                        Text(url.lastPathComponent).textStyle(.captionMedium).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle).frame(maxWidth: 160)
                        AIconButton("xmark", size: .sm, help: "Remove " + url.lastPathComponent) { store.removeAttachment(url, from: draft) }
                    }
                    .padding(.leading, Space.x8).frame(height: Space.scaled(24))
                    .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
                    .stroked(P.border, radius: Radius.r2)
                    .help(url.path)
                }
            }.padding(2)
        }.frame(height: 32).padding(.horizontal, 10).padding(.top, 6)
    }

    private var laneRow: some View {
        let lanes = store.framework.laneRoles
        let role = lanes.first { $0.name == draft.lane?.role }
        return HStack(alignment: .center, spacing: Space.x8) {
            SessionChip(value: draft.lane?.role.isEmpty == false ? draft.lane?.role ?? "" : "Role", help: "Lane role", symbol: "arrow.triangle.branch") { roles.toggle() }
                .popover(isPresented: $roles, arrowEdge: .top) {
                    AFinder(placeholder: "Lane role", width: Space.scaled(320), sections: { state in
                        [FinderSection(id: "roles", items: FinderState.filter(lanes.map { FinderItem(id: $0.name ?? "", title: $0.name ?? "Role", subtitle: $0.summary, checked: $0.name == draft.lane?.role) }, query: state.query))]
                    }, onSelect: { item, _ in draft.lane?.role = item.id; roles = false }, onClose: { roles = false })
                }
            AField(text: Binding(get: { draft.lane?.ref ?? "" }, set: { draft.lane?.ref = $0 }), placeholder: role?.ref?.help ?? "Reference", mono: true)
            AButton("Start lane", kind: .primary, size: .sm, help: "Start this framework lane") { Task { await store.startLane(draft) } }
                .disabled(!store.canStartLane(draft))
            AButton("Cancel", kind: .quiet, size: .sm) { draft.lane = nil }
        }
    }

    @ViewBuilder private func failureView(_ failure: Envelope) -> some View {
        let slow = ["timeout", "operation_outcome_unknown"].contains(failure.code ?? "")
        let lane = draft.requestedLane != nil
        VStack(alignment: .leading, spacing: Space.x8) {
            ErrorBlock(message: slow ? "Still starting…" : failure.error?.message ?? "Could not start",
                       hint: slow ? lane ? "The lane may have started. Look for it in the sidebar before you retry; Retry can start another one."
                           : "Retry is safe: it returns the same thread if it already started." : hint(failure),
                       command: "airship " + Shell.join(CLIArgs.full(draft.command, host: nil)))
            HStack(spacing: Space.x8) {
                AButton("Retry", kind: .secondary, size: .sm, help: lane ? "Start the lane again with the same request" : "Retry with the same request; never starts a second thread") { store.retryLaunch(draft) }
                    .disabled(!store.canRetry(draft))
                if !draft.pendingText.isEmpty {
                    AButton("Edit", kind: .quiet, size: .sm) {
                        draft.pendingText = ""; draft.failure = nil
                        NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
                    }
                }
                if failure.code == "no_capacity" {
                    AButton("Raise limit…", kind: .quiet, size: .sm) { store.settingsTab = "Hosts"; store.settingsOpen = true }
                }
                if ["runtime_logged_out", "runtime_not_installed"].contains(failure.code ?? "") {
                    AButton("Accounts…", kind: .quiet, size: .sm) { store.openAccounts(host: draft.requestedLane?.host ?? draft.attempt?.target.host ?? draft.target.host) }
                }
                if failure.code == "invalid_value", draft.pendingText.isEmpty {
                    AButton("Choose folder…", kind: .quiet, size: .sm) { NotificationCenter.default.post(name: .airshipSessionChip, object: ComposerChipKey.place.rawValue) }
                }
                if !lane || store.machineRemoved(draft.target.host), let blocked = store.threadBlock(draft.target.host), blocked != failure.error?.message { NewThreadNote(text: blocked, warns: true) }
            }
        }
    }

    private func hint(_ failure: Envelope) -> String? {
        if let hint = failure.error?.hint { return hint }
        switch failure.code {
        case "runtime_not_installed", "runtime_logged_out": return "Choose an installed, signed-in agent or another machine."
        case "no_capacity": return "Raise this machine's limit, stop an idle thread, or pick another machine."
        case "unreachable": return "Check the machine connection, then retry or pick another machine."
        default: return failure.error?.details?.display
        }
    }

    private func send() {
        guard canSend else { return }
        store.beginLaunch(draft)
    }

    private func chooseFiles() {
        guard !store.mock else { return }
        let panel = NSOpenPanel()
        panel.canChooseFiles = true; panel.canChooseDirectories = false; panel.allowsMultipleSelection = true
        panel.begin { response in
            Task { @MainActor in if response == .OK { store.dropFiles(DroppedFiles(urls: panel.urls), on: draft) } }
        }
    }
}

extension AirshipStore {
    var sessionSuggestions: [SessionSuggestion] {
        NewThreadSuggestions.sessions(units: units, history: hosts.flatMap { host in (frames[host]?.history ?? []).map { (host, $0) } })
    }
    var folderSuggestions: [ProjectEntry] { NewThreadSuggestions.folders(index: projectIndex, snapshot: launchCatalog.snapshot) }
    func suggestions(for target: LaunchTarget) -> (sessions: [SuggestionItem], folders: [SuggestionItem]) {
        (sessionSuggestions.map { NewThreadSuggestions.item($0, label: label($0.host), stale: isStale($0.host), connected: canMutate($0.host)) },
         folderSuggestions.map { entry in
             let host = entry.host ?? ""
             return NewThreadSuggestions.item(entry, label: label(host), reachable: launchCatalog.snapshot.host(host)?.isReachable != false, target: target)
         })
    }
}

private struct ComposerColumn: ViewModifier {
    let wide: Bool
    func body(content: Content) -> some View {
        content.frame(maxWidth: Space.scaled(720)).padding(.horizontal, wide ? Space.x24 : Space.x12).frame(maxWidth: .infinity)
    }
}

struct NewThreadSuggestionList: View {
    @Environment(AirshipStore.self) private var store
    let target: LaunchTarget
    let wide: Bool
    let highlight: String?
    let resuming: String?
    let choose: (SuggestionItem) -> Void

    static let top = "suggestions-top"

    var body: some View {
        let (sessions, folders) = store.suggestions(for: target)
        let waiting = !store.hosts.isEmpty && !store.hosts.contains { store.frames[$0] != nil }
        let layout = wide ? AnyLayout(HStackLayout(alignment: .top, spacing: Space.x24)) : AnyLayout(VStackLayout(alignment: .leading, spacing: Space.x16))
        VStack(spacing: Space.x12) {
            layout {
                group("Continue", loading: waiting, isEmpty: sessions.isEmpty, empty: "Threads you start appear here to pick up again.") {
                    ForEach(sessions) { row($0) }
                }
                group("Folders", loading: store.launchCatalog.refreshing, isEmpty: folders.isEmpty, empty: "Folders you work in appear here. Choose one with the folder selector.") {
                    ForEach(folders) { row($0) }
                }
            }
            if !sessions.isEmpty || !folders.isEmpty {
                HStack(spacing: Space.x4) {
                    KeyCap("↓", dim: true, compact: true); KeyCap("↑", dim: true, compact: true)
                    Text("to browse").textStyle(.caption).foregroundStyle(P.text3)
                    KeyCap("⏎", dim: true, compact: true).padding(.leading, Space.x6)
                    Text("to choose").textStyle(.caption).foregroundStyle(P.text3)
                }
                .accessibilityHidden(true)
            }
        }
    }

    private func group<Rows: View>(_ title: String, loading: Bool, isEmpty: Bool, empty: String, @ViewBuilder rows: () -> Rows) -> some View {
        VStack(alignment: .leading, spacing: Space.x4) {
            HStack(spacing: Space.x6) {
                Text(title).textStyle(.micro).foregroundStyle(P.text3).accessibilityAddTraits(.isHeader)
                if loading && !isEmpty { ASpinner(size: 8, color: P.text3).accessibilityLabel("Refreshing " + title) }
            }
            .padding(.horizontal, Space.x8).frame(height: Space.groupH)
            if !isEmpty { rows() }
            else if loading { LoadingBlock(rows: [0.7, 0.5], delay: 0.15, inset: false).padding(.horizontal, Space.x8) }
            else {
                Text(empty).textStyle(.small).foregroundStyle(P.text3).fixedSize(horizontal: false, vertical: true)
                    .padding(.horizontal, Space.x8).padding(.vertical, Space.x6)
            }
        }
        .frame(maxWidth: .infinity, alignment: .topLeading)
        .accessibilityElement(children: .contain).accessibilityLabel(title)
    }

    private func row(_ item: SuggestionItem) -> some View {
        SuggestionRow(item: item, busy: resuming == item.id, highlighted: highlight == item.id) { choose(item) }.id(item.id)
    }
}

private struct SuggestionRow: View {
    let item: SuggestionItem
    let busy: Bool
    let highlighted: Bool
    let action: () -> Void
    @State private var hover = false
    @State private var focus = AFocus.shared
    @FocusState private var focused: Bool

    var body: some View {
        Button(action: action) {
            HStack(spacing: Space.x8) {
                Image(systemName: item.symbol).font(.system(size: Space.scaled(12))).foregroundStyle(P.text3).frame(width: Space.scaled(18))
                VStack(alignment: .leading, spacing: 0) {
                    Text(item.title).textStyle(.body).foregroundStyle(P.text).lineLimit(1)
                    Text(item.detail).textStyle(.caption).foregroundStyle(P.text3).lineLimit(1).truncationMode(.middle)
                }
                .layoutPriority(1)
                Spacer(minLength: Space.x4)
                if busy { ASpinner(size: 10, color: P.text3) }
                else if item.checked { Image(systemName: "checkmark").font(.system(size: Space.scaled(10), weight: .semibold)).foregroundStyle(P.text2) }
                else if !item.trailing.isEmpty { Text(item.trailing).textStyle(.caption).foregroundStyle(P.text3).lineLimit(1).fixedSize() }
            }
            .padding(.horizontal, Space.x8).frame(height: Space.scaled(44))
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(highlighted ? P.active : hover && item.blocked == nil ? P.hover : .clear, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
            .contentShape(Rectangle())
            .opacity(item.blocked == nil ? 1 : 0.55)
        }
        .buttonStyle(.plain).disabled(item.blocked != nil || busy)
        .focused($focused).focusEffectDisabled().focusRing(focused && focus.viaKeyboard, radius: Radius.r3)
        .onHover { hover = $0 }
        .help(item.blocked ?? item.help)
        .accessibilityLabel(item.spoken)
        .accessibilityHint(item.blocked ?? item.help)
        .accessibilityAddTraits(item.checked || highlighted ? [.isButton, .isSelected] : .isButton)
    }
}

private struct NewThreadNote: View {
    let text: String
    var warns = false
    var action: String? = nil
    var perform: () -> Void = {}

    var body: some View {
        HStack(spacing: Space.x6) {
            if warns { ADot(color: P.warnDot, size: 5) }
            Text(text).textStyle(.caption).foregroundStyle(P.text3).lineLimit(2)
            if let action { AButton(action, kind: .link, size: .sm, action: perform) }
        }
        .frame(minHeight: Space.scaled(16))
    }
}
