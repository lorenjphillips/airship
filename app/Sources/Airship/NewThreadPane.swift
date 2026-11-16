import SwiftUI
import AppKit

struct NewThreadPane: View {
    @Environment(AirshipStore.self) private var store
    @Bindable var draft: ThreadDraft
    @State private var focused = false
    @State private var overflow = false
    @State private var roles = false

    private var snapshot: LaunchSnapshot { store.launchCatalog.snapshot }
    private var canSend: Bool { draft.hasText && !draft.busy && store.canMutate(draft.target.host) }

    var body: some View {
        VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: Space.x12) {
                    if draft.busy || !draft.pendingText.isEmpty { starting } else { recents }
                }
                .frame(maxWidth: 720, alignment: .leading)
                .padding(.horizontal, 24).padding(.top, Space.x24)
                .frame(maxWidth: .infinity)
            }
            dock
        }
        .background(P.canvas)
        .onChange(of: draft.text) { _, _ in store.saveNewDraft(draft) }
    }

    @ViewBuilder private var starting: some View {
        if !draft.pendingText.isEmpty {
            Text(draft.pendingText).textStyle(.body).foregroundStyle(P.text).textSelection(.enabled)
                .padding(.horizontal, Space.x12).padding(.vertical, Space.x8)
                .background(P.surface, in: RoundedRectangle(cornerRadius: Radius.r4, style: .continuous))
                .frame(maxWidth: .infinity, alignment: .trailing)
        }
        HStack(spacing: Space.x6) {
            ASpinner(size: 10, color: P.text3)
            Text(draft.message.isEmpty ? "Starting…" : draft.message).textStyle(.caption).foregroundStyle(P.text3)
        }
    }

    @ViewBuilder private var recents: some View {
        let rows = store.projectIndex.recents(limit: 6)
        Text("New thread").font(.appSystem(size: 20, weight: .semibold)).foregroundStyle(P.text)
        if rows.isEmpty {
            Text("Type a message to start. Pick the folder, agent and model below.").textStyle(.body).foregroundStyle(P.text3)
        } else {
            Text("Recent").textStyle(.captionMedium).foregroundStyle(P.text3).padding(.top, Space.x4)
            VStack(spacing: 0) {
                ForEach(Array(rows.enumerated()), id: \.offset) { _, entry in
                    RecentProjectRow(entry: entry, machine: store.label(entry.host ?? ""), agent: agentLabel(entry),
                                     selected: entry.host == draft.target.host && entry.path == draft.target.cwd,
                                     disabled: snapshot.host(entry.host ?? "")?.isReachable == false) { use(entry) }
                }
            }
        }
    }

    private func agentLabel(_ entry: ProjectEntry) -> String {
        guard let runtime = entry.runtime, !runtime.isEmpty else { return "" }
        let agent = snapshot.host(entry.host ?? "")?.agent(runtime: runtime, account: entry.account ?? "")
        let model = entry.model.flatMap { $0.isEmpty ? nil : agent?.model($0)?.name ?? ModelDisplay.readable($0) }
        return [RuntimeName.label(runtime), model].compactMap { $0 }.joined(separator: " · ")
    }

    private func use(_ entry: ProjectEntry) {
        store.editDraft(draft) { target in
            target.host = entry.host ?? target.host; target.cwd = entry.path ?? target.cwd; target.worktree = false
            if let runtime = entry.runtime, !runtime.isEmpty {
                target.runtime = runtime; target.account = entry.account ?? ""
                target.model = entry.model ?? ""; target.effort = entry.effort ?? ""; target.provider = ""
            }
        }
        NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
    }

    private var dock: some View {
        VStack(alignment: .leading, spacing: Space.x8) {
            if let failure = draft.failure, !draft.busy { failureView(failure) }
            if draft.lane != nil { laneRow }
            VStack(spacing: 0) {
                if !draft.attachments.isEmpty { attachments }
                ChatPrompt(text: $draft.text, autofocus: ShellState.shared.terminalAutofocus, enabled: !draft.busy, onSend: send,
                           onFiles: { urls in attach(urls) }, onFocusChange: { focused = $0 })
                    .frame(height: promptHeight)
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
            footnote
        }
        .frame(maxWidth: 720).padding(.horizontal, 24).padding(.top, 10).padding(.bottom, 12)
        .frame(maxWidth: .infinity).background(P.canvas)
    }

    private var promptHeight: CGFloat {
        Space.scaled(min(144, max(60, CGFloat(draft.text.components(separatedBy: "\n").count) * 20 + 24)))
    }

    @ViewBuilder private var footnote: some View {
        if !store.canMutate(draft.target.host) {
            Text("Not connected to " + store.label(draft.target.host) + ". The draft is kept.").textStyle(.caption).foregroundStyle(P.warnFg)
        } else if let issue = LaunchResolver.issue(draft.target, snapshot: snapshot) {
            HStack(spacing: Space.x6) {
                Text(issue.message).textStyle(.caption).foregroundStyle(P.warnFg)
                if issue == .signedOut || issue == .notInstalled {
                    AButton("Accounts…", kind: .link, size: .sm) { store.settingsTab = "Accounts"; store.settingsOpen = true }
                }
            }
        } else if draft.text.hasPrefix("/") {
            Text("Commands run once the thread exists; this text is kept as its first draft.").textStyle(.caption).foregroundStyle(P.text3)
        } else if !draft.attachments.isEmpty {
            Text("Files upload when the thread starts. Press Return again there to send.").textStyle(.caption).foregroundStyle(P.text3)
        } else if let permissions = store.permissions(draft.target.host), permissions.mode != "ask" {
            Text(PermissionMark.label(permissions.mode)).textStyle(.caption).foregroundStyle(permissions.mode == "unattended" ? P.warnFg : P.text3)
        }
    }

    private var attachments: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 4) {
                ForEach(draft.attachments, id: \.self) { url in
                    HStack(spacing: 4) {
                        Image(systemName: "doc").font(.system(size: 10)).foregroundStyle(P.text3)
                        Text(url.lastPathComponent).textStyle(.captionMedium).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle).frame(maxWidth: 160)
                        AIconButton("xmark", size: .sm, help: "Remove " + url.lastPathComponent) { draft.attachments.removeAll { $0 == url } }
                    }
                    .padding(.leading, Space.x8).frame(height: Space.scaled(24))
                    .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
                    .help(url.path)
                }
            }.padding(2)
        }.frame(height: 32).padding(.horizontal, 10).padding(.top, 6)
    }

    private var laneRow: some View {
        let lanes = store.framework.laneRoles
        let role = lanes.first { $0.name == draft.lane?.role }
        let valid = role.map { $0.ref?.type == "none" || $0.accepts(ref: draft.lane?.ref ?? "") } ?? false
        return HStack(alignment: .center, spacing: Space.x8) {
            SessionChip(value: draft.lane?.role.isEmpty == false ? draft.lane?.role ?? "" : "Role", help: "Lane role", symbol: "arrow.triangle.branch") { roles.toggle() }
                .popover(isPresented: $roles, arrowEdge: .top) {
                    AFinder(placeholder: "Lane role", width: Space.scaled(320), sections: { state in
                        [FinderSection(id: "roles", items: FinderState.filter(lanes.map { FinderItem(id: $0.name ?? "", title: $0.name ?? "Role", subtitle: $0.summary, checked: $0.name == draft.lane?.role) }, query: state.query))]
                    }, onSelect: { item, _ in draft.lane?.role = item.id; roles = false }, onClose: { roles = false })
                }
            AField(text: Binding(get: { draft.lane?.ref ?? "" }, set: { draft.lane?.ref = $0 }), placeholder: role?.ref?.help ?? "Reference", mono: true)
            AButton("Start lane", kind: .primary, size: .sm, help: "Start this framework lane") { Task { await store.startLane(draft) } }
                .disabled(!valid || draft.busy)
            AButton("Cancel", kind: .quiet, size: .sm) { draft.lane = nil }
        }
    }

    @ViewBuilder private func failureView(_ failure: Envelope) -> some View {
        let slow = ["timeout", "operation_outcome_unknown"].contains(failure.code ?? "")
        VStack(alignment: .leading, spacing: Space.x8) {
            ErrorBlock(message: slow ? "Still starting…" : failure.error?.message ?? "Could not start",
                       hint: slow ? "Retry is safe: it returns the same thread if it already started." : hint(failure),
                       command: "airship " + Shell.join(CLIArgs.full(draft.command, host: nil)))
            HStack(spacing: Space.x8) {
                AButton("Retry", kind: .secondary, size: .sm, help: "Retry with the same request; never starts a second thread") { send() }
                    .disabled(!store.canMutate(draft.target.host))
                if failure.code == "no_capacity" {
                    AButton("Raise limit…", kind: .quiet, size: .sm) { store.settingsTab = "Hosts"; store.settingsOpen = true }
                }
                if ["runtime_logged_out", "runtime_not_installed"].contains(failure.code ?? "") {
                    AButton("Accounts…", kind: .quiet, size: .sm) { store.settingsTab = "Accounts"; store.settingsOpen = true }
                }
                if failure.code == "invalid_value" {
                    AButton("Choose folder…", kind: .quiet, size: .sm) { NotificationCenter.default.post(name: .airshipSessionChip, object: ComposerChipKey.place.rawValue) }
                }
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
        Task { await store.launchDraft(draft) }
    }

    private func attach(_ urls: [URL]) {
        for url in urls where !draft.attachments.contains(url) { draft.attachments.append(url) }
    }

    private func chooseFiles() {
        guard !store.mock else { return }
        let panel = NSOpenPanel()
        panel.canChooseFiles = true; panel.canChooseDirectories = false; panel.allowsMultipleSelection = true
        panel.begin { response in
            Task { @MainActor in if response == .OK { attach(panel.urls) } }
        }
    }
}

private struct RecentProjectRow: View {
    let entry: ProjectEntry
    let machine: String
    let agent: String
    let selected: Bool
    let disabled: Bool
    let action: () -> Void
    @State private var hover = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: Space.x8) {
                Image(systemName: entry.repository == true ? "folder.badge.gearshape" : "folder").font(.system(size: Space.scaled(12))).foregroundStyle(P.text3).frame(width: Space.scaled(16))
                Text(entry.name ?? ProjectPath.name(entry.path ?? "")).textStyle(.small).foregroundStyle(disabled ? P.text4 : P.text).lineLimit(1)
                Text(machine).textStyle(.caption).foregroundStyle(P.text2).lineLimit(1)
                    .padding(.horizontal, Space.x6).frame(height: Space.scaled(16)).background(P.inset, in: Capsule())
                Text(ProjectPath.abbreviated(entry.path ?? "")).textStyle(.monoCaption).foregroundStyle(P.text3).lineLimit(1).truncationMode(.head)
                Spacer(minLength: Space.x8)
                if !agent.isEmpty { Text(agent).textStyle(.caption).foregroundStyle(P.text3).lineLimit(1) }
                if let age = ProjectPath.age(entry.last_used) { Text(age).textStyle(.caption).foregroundStyle(P.text3).frame(minWidth: Space.scaled(24), alignment: .trailing) }
            }
            .padding(.horizontal, Space.x8).frame(height: Space.scaled(30))
            .background(selected ? P.active : hover ? P.hover : .clear, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).disabled(disabled)
        .onHover { hover = $0 }
        .help(disabled ? machine + " is not reachable" : "Use this folder, agent and model")
        .accessibilityLabel((entry.name ?? "") + ", " + machine)
    }
}
