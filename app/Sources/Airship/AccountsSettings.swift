import SwiftUI

struct AccountForm {
    var runtime = "claude" { didSet { if runtime != oldValue { revision += 1 } } }
    var name = "" { didSet { if name != oldValue { revision += 1 } } }
    private var revision = 0

    mutating func added(_ submitted: AccountForm) {
        if revision == submitted.revision { name = "" }
    }
}

struct AccountsSettings: View {
    @Environment(AirshipStore.self) private var store
    let host: String
    @State private var hostOpen = false
    @State private var busy: String?
    @State private var failure: Envelope?
    @State private var failed: String?
    @State private var removing: String?
    @State private var menu: String?
    @State private var command = ""
    @State private var form = AccountForm()
    @State private var action: AccountAction?
    @State private var revision = 0
    @State private var listErrors: [String: Envelope] = [:]

    private var accounts: [RuntimeAccount] { store.launchCatalog.snapshot.accounts[host] ?? [] }
    private var runtimes: [String] {
        var seen = Set<String>()
        return (["claude", "codex", "antigravity"] + accounts.compactMap(\.runtime)).filter { seen.insert($0).inserted }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Space.x20) {
            HStack(spacing: Space.x8) {
                Text("Machine").textStyle(.small).foregroundStyle(P.text2)
                SessionChip(value: host.isEmpty ? "This Mac" : store.label(host), editable: store.hosts.count > 1, help: "Accounts live on each machine", symbol: "desktopcomputer") { hostOpen.toggle() }
                    .popover(isPresented: $hostOpen, arrowEdge: .bottom) {
                        AFinder(placeholder: "Machine", width: Space.scaled(260), sections: { state in
                            [FinderSection(id: "hosts", items: FinderState.filter(store.hosts.map { FinderItem(id: $0, title: store.label($0), icon: .symbol("desktopcomputer"), checked: $0 == host) }, query: state.query))]
                        }, onSelect: { item, _ in store.settingsAccountHost = item.id; hostOpen = false }, onClose: { hostOpen = false })
                    }
                Spacer()
                if store.launchCatalog.refreshing { ASpinner(size: 10, color: P.text3) }
                AButton("Refresh", kind: .quiet, size: .sm, help: "Read sign-in state and usage again") { reload() }
            }
            ForEach(listErrors.keys.sorted(), id: \.self) { machine in
                if let error = listErrors[machine], machine == host || error.needsUpdate {
                    ErrorBlock(message: error.needsUpdate ? "Update Airship on " + store.label(machine) : error.error?.message ?? "Could not load accounts",
                               hint: error.error?.hint ?? "Check this machine’s connection and service version.",
                               command: "airship " + Shell.join(["accounts", "ls", "--host", machine]), retry: reload)
                }
            }
            ForEach(runtimes, id: \.self) { runtime in
                VStack(alignment: .leading, spacing: Space.x8) {
                    Text(RuntimeName.label(runtime)).textStyle(.heading).foregroundStyle(P.text)
                    let rows = accounts.filter { $0.runtime == runtime }
                    if rows.isEmpty {
                        Text("No accounts reported on this machine.").textStyle(.small).foregroundStyle(P.text3)
                    }
                    ForEach(rows) { account in row(account) }
                }
            }
            Hairline()
            VStack(alignment: .leading, spacing: Space.x8) {
                Text("Add account").textStyle(.heading).foregroundStyle(P.text)
                HStack(alignment: .center, spacing: Space.x8) {
                    ASegmented([ASegment("claude", "Claude Code"), ASegment("codex", "Codex"), ASegment("antigravity", "Antigravity")], selection: $form.runtime, size: .sm).frame(width: Space.scaled(320))
                    AField(text: $form.name, placeholder: "name, such as work", mono: true, onSubmit: add).frame(maxWidth: Space.scaled(200))
                    AButton("Add", kind: .primary, size: .sm, loading: busy == "add", help: "Create a separate sign-in for this agent on " + store.label(host), action: add)
                        .disabled(!AccountCommands.validName(form.name) || busy != nil)
                }
                Text("Each account is its own sign-in. Add one, then sign in from its row. Lowercase letters, digits and dashes.").textStyle(.caption).foregroundStyle(P.text3)
            }
            if let failure, failed == nil {
                ErrorBlock(message: failure.error?.message ?? "Account command failed", hint: failure.error?.hint, command: command)
            }
        }
        .onChange(of: host) { _, _ in
            hostOpen = false; removing = nil; menu = nil; failure = nil; failed = nil
        }
        .sheet(item: $action) { AccountMachinesSheet(action: $0).environment(store) }
        .task(id: store.accountHosts + [String(revision)]) {
            guard store.settingsOpen || store.mock else { return }
            if store.mock { store.refreshLaunchCatalog(force: true); return }
            let errors = await store.launchCatalog.listAccounts(runner: store.cli, hosts: store.accountHosts)
            if !Task.isCancelled { listErrors = errors }
        }
    }

    private func row(_ account: RuntimeAccount) -> some View {
        let id = account.id ?? ""
        let model = store.runtimeSignIn(host: host, runtime: account.runtime ?? "", account: account.displayName)
        let group = store.machines(model)
        let standing = account.standing(model, listedAt: store.launchCatalog.accountsListedAt[host])
        return VStack(alignment: .leading, spacing: Space.x6) {
            HStack(spacing: Space.x8) {
                ProviderLogo(brand: ComposerLabels.brand(account.runtime ?? ""))
                VStack(alignment: .leading, spacing: 0) {
                    HStack(spacing: Space.x6) {
                        Text(account.displayName).textStyle(.bodyMedium).foregroundStyle(P.text)
                        if account.default == true { Text("Default").textStyle(.caption).foregroundStyle(P.text3) }
                    }
                    if !account.identity.isEmpty { Text(account.identity).textStyle(.caption).foregroundStyle(P.text2).textSelection(.enabled) }
                }
                Spacer(minLength: Space.x8)
                AChip(standing == .limited ? ComposerLabels.reset(account.exhausted_until) ?? "Limit reached" : standing.rawValue, tone: standing.tone)
                if standing.needsSignIn, model.phase == .idle {
                    AButton("Sign in", kind: .primary, size: .sm, loading: model.busy, help: "Sign in to this account on " + store.label(host)) { store.startSignIn(model) }
                }
                let items = actions(account, model: model, standing: standing)
                if !items.isEmpty {
                    AIconButton(.more, help: "More actions for " + account.displayName) { menu = id }
                        .popover(isPresented: Binding(get: { menu == id }, set: { if !$0, menu == id { menu = nil } }), arrowEdge: .bottom) { AMenu(items: items) { menu = nil } }
                }
            }
            AccountMarkers(group: group)
            if group.canStart {
                AButton("Sign in on every machine", kind: .secondary, size: .sm) {
                    action = AccountAction(group: group)
                    Task { await group.begin() }
                }.disabled(group.signingOut || group.working && !group.started)
            }
            if model.phase != .idle, action == nil { SignInFlow(model: model) }
            if removing == id {
                HStack(alignment: .center, spacing: Space.x8) {
                    Text(AccountCommands.removalPrompt(name: account.displayName, runtime: RuntimeName.label(account.runtime ?? ""), machine: store.label(host)))
                        .textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: Space.x8)
                    AButton("Cancel", kind: .quiet, size: .sm, help: "Keep this account") { removing = nil }
                    AButton("Remove " + account.displayName, kind: .destructive, size: .sm, help: "Delete this account's sign-in and stored data on " + store.label(host)) {
                        removing = nil
                        run(AccountCommands.remove(id), tag: "rm:" + id, row: id)
                    }
                }
                .accessibilityElement(children: .contain)
            }
            if let failure, failed == id {
                ErrorBlock(message: failure.error?.message ?? "Account command failed", hint: failure.error?.hint ?? AccountCommands.removalHint(code: failure.code), command: command)
            }
            ForEach(Array((account.windows ?? []).enumerated()), id: \.offset) { _, window in
                HStack(spacing: Space.x8) {
                    Text(window.id ?? "window").textStyle(.caption).foregroundStyle(P.text3).frame(width: Space.scaled(28), alignment: .leading)
                    FinderMeter(value: window.used_percent ?? 0)
                    Text("\(Int((window.used_percent ?? 0).rounded()))%").textStyle(.caption).foregroundStyle(P.text2)
                    if let reset = ComposerLabels.reset(window.resets_at) { Text(reset).textStyle(.caption).foregroundStyle(P.text3) }
                }
            }
        }
        .padding(Space.x12)
        .background(P.surface, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
        .stroked(P.border, radius: Radius.r3)
        .disabled(busy != nil)
        .task(id: group.hosts + [id, String(revision)]) { await group.refresh() }
    }

    private func actions(_ account: RuntimeAccount, model: RuntimeSignInModel, standing: RuntimeAccount.Standing) -> [AMenuItem] {
        let id = account.id ?? ""
        var items: [AMenuItem] = []
        if !standing.needsSignIn, standing != .notInstalled, model.phase == .idle { items.append(AMenuItem("Sign in again") { store.startSignIn(model) }) }
        if account.default != true { items.append(AMenuItem("Make default", subtitle: "Use for new threads on this machine") { run(AccountCommands.makeDefault(id), tag: "default:" + id, row: id) }) }
        let group = store.machines(model)
        if !group.rows.isEmpty, !group.working, !group.signingOut {
            items.append(AMenuItem("Sign out everywhere…", destructive: true, separatorBefore: true) { action = AccountAction(group: group, signOut: true) })
        }
        if account.removable { items.append(AMenuItem("Remove…", destructive: true, separatorBefore: !items.isEmpty) { removing = id; failure = nil; failed = nil }) }
        return items
    }

    private func reload() { revision += 1 }

    private func add() {
        guard AccountCommands.validName(form.name) else { return }
        let submitted = form
        let args = AccountCommands.add(runtime: submitted.runtime, name: submitted.name)
        run(args, tag: "add") { form.added(submitted) }
    }

    private func run(_ args: [String], tag: String, row: String? = nil, done: @escaping () -> Void = {}) {
        guard busy == nil, !host.isEmpty else { return }
        busy = tag; failure = nil; failed = nil; removing = nil
        let target = host
        Task {
            let result = await store.cli.run(args, host: target)
            busy = nil
            if result.succeeded {
                if store.accountsHost == target { done() }
                reload()
            } else if store.accountsHost == target {
                command = "airship " + Shell.join(CLIArgs.full(args, host: target))
                failure = result; failed = row
            }
        }
    }
}

extension RuntimeAccount {
    enum Standing: String {
        case signingIn = "Signing in", signedOut = "Signed out", unknown = "Not checked", notInstalled = "Not installed", limited = "Limit reached", signedIn = "Signed in"
        var needsSignIn: Bool { self == .signedOut || self == .unknown }
        var tone: Tone {
            switch self {
            case .signingIn: return .info
            case .signedOut: return .warn
            case .unknown, .notInstalled: return .neutral
            case .limited: return .bad
            case .signedIn: return .ok
            }
        }
    }

    var removable: Bool { displayName != "default" }

    @MainActor func standing(_ model: RuntimeSignInModel, listedAt: Date? = nil, at now: Double = Date().timeIntervalSince1970) -> Standing {
        if model.snapshot?.active == true { return .signingIn }
        if model.snapshot?.state == "not_installed" { return .notInstalled }
        let known = model.snapshot?.signedIn, newer = model.answeredAt.map { $0 > listedAt ?? .distantPast } == true
        guard let signed = model.phase == .done ? true : newer ? known ?? (model.unconfirmed ? nil : signed_in) : signed_in ?? known else { return .unknown }
        return !signed ? .signedOut : exhausted(at: now) ? .limited : .signedIn
    }
}

struct AccountSwitchFailure {
    let result: Envelope
    let command: String
}

@MainActor extension AirshipStore {
    var accountsHost: String { settingsAccountHost ?? hosts.first ?? "" }

    func openAccounts(host: String?) {
        settingsAccountHost = host
        settingsTab = "Accounts"
        if settingsOpen, !mock { ShellSettingsWindow.shared.set(open: true, store: self) }
        settingsOpen = true
    }

    @discardableResult func switchAccount(_ unit: Unit, to next: String, host: String) async -> AccountSwitchFailure? {
        let args = UnitAccount.restartArgv(unit, account: next)
        let result = await action(args, host: host, silent: true)
        guard result.succeeded else {
            return AccountSwitchFailure(result: result, command: "airship " + Shell.join(CLIArgs.full(args, host: host)))
        }
        setToast(Toast(message: "Continuing on " + AccountID.name(next), error: false))
        refreshLaunchCatalog(force: true)
        return nil
    }

    func openSignIn(_ model: RuntimeSignInModel, finished: Set<String>, unit: String) {
        let host = model.terminalHost, key = host + "|" + unit
        signInPanes[key] = SignInPane(model: model, finished: finished, previous: terminal?.id == key ? signInPanes[key]?.previous : terminal)
        refresh()
        settingsOpen = false
        if !mock { ShellSettingsWindow.shared.set(open: false, store: self); ShellState.shared.mainWindow?.makeKeyAndOrderFront(nil) }
        terminalModes[key] = true
        ShellState.shared.selection = .unit(host: host, name: unit)
        ShellState.shared.terminalAutofocus = true
        openTerminal(host, unit, title: "Sign in")
    }
}

struct LimitCard: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    let unit: Unit
    let blocked: Blocked
    @State private var busy = false
    @State private var others = false
    @State private var waiting: String?
    @State private var failure: AccountSwitchFailure?

    private var runtime: String { unit.runtime ?? "" }
    private var account: String { blocked.account ?? unit.account ?? "" }
    private var key: String { account + "|" + String(blocked.until ?? 0) }

    var body: some View {
        let snapshot = store.launchCatalog.snapshot
        let alternative = LaunchResolver.alternative(to: account, runtime: runtime, host: term.host, snapshot: snapshot)
        let multiple = LaunchResolver.multipleAccounts(snapshot, host: term.host, runtime: runtime)
        if waiting != key {
            VStack(alignment: .leading, spacing: Space.x8) {
                HStack(spacing: Space.x8) {
                    Image(systemName: "hourglass").foregroundStyle(P.warnFg)
                    Text(LimitNotice.title(runtime: runtime, account: account, multiple: multiple)).textStyle(.bodyMedium).foregroundStyle(P.text)
                }
                Text(LimitNotice.detail(until: blocked.until, alternative: alternative)).textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
                HStack(spacing: Space.x8) {
                    if let alternative, let id = alternative.id {
                        AButton("Continue on " + alternative.displayName, kind: .primary, size: .sm, loading: busy, help: "Restart this conversation under the other account") { switchTo(id) }
                    }
                    if snapshot.accounts(host: term.host, runtime: runtime).count > 2 {
                        AButton("Other account…", kind: .secondary, size: .sm) { others.toggle() }
                            .popover(isPresented: $others, arrowEdge: .top) {
                                AgentFinder(host: term.host, runtime: runtime, selected: (runtime, account), choose: { _, next, _ in others = false; switchTo(next) }, close: { others = false })
                            }
                    }
                    if alternative == nil {
                        AButton("Accounts…", kind: .secondary, size: .sm, help: "Add or sign in to another account") { store.openAccounts(host: term.host) }
                    }
                    AButton("Wait", kind: .quiet, size: .sm, help: "Hide this until the limit changes") { waiting = key }
                }.disabled(busy || !store.canMutate(term.host))
                if let failure {
                    ErrorBlock(message: failure.result.error?.message ?? "Could not switch account", hint: failure.result.error?.hint, command: failure.command)
                }
            }
            .padding(Space.cardPad)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(P.warnSoft, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
            .accessibilityElement(children: .contain)
        }
    }

    private func switchTo(_ next: String) {
        guard !busy, AccountID.name(next) != AccountID.name(account) else { return }
        busy = true; failure = nil
        Task {
            failure = await store.switchAccount(unit, to: next, host: term.host)
            busy = false
        }
    }
}
