import SwiftUI

struct UsageIndicator: View {
    @Environment(AirshipStore.self) private var store
    @State private var showing = false
    @State private var board = UsageBoard()

    var body: some View {
        TimelineView(.periodic(from: .now, by: 60)) { context in
            let now = context.date.timeIntervalSince1970
            let rows = store.planAccounts
            HStack(spacing: Space.x4) {
                if UsageSummary.nearLimit(rows, at: now) {
                    Circle().fill(P.warnDot).frame(width: Space.x6, height: Space.x6).accessibilityLabel("Near plan limit")
                }
                AButton(UsageSummary.title(rows, at: now), kind: .quiet, size: .sm, key: Shortcuts.key(.usage),
                        help: "Plan limits for each signed-in account, and token spend per machine") { showing = true }
            }
        }
        .monospacedDigit()
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, Space.x16).padding(.vertical, Space.x8)
        .popover(isPresented: $showing, arrowEdge: .top) { UsagePanel(board: board, close: { showing = false }).environment(store) }
        .task { board.readAccounts(runner: store.cli, catalog: store.launchCatalog, hosts: store.answeringHosts) }
        .onChange(of: store.hosts) { _, _ in board.readAccounts(runner: store.cli, catalog: store.launchCatalog, hosts: store.answeringHosts) }
        .onChange(of: store.usagePulses) { old, new in
            let moved = store.answeringHosts.filter { new[$0]?.moved(from: old[$0] ?? UsagePulse(nil)) == true }
            board.readAccounts(runner: store.cli, catalog: store.launchCatalog, hosts: moved, follow: true)
        }
        .onDisappear { board.cancel() }
    }
}

@MainActor extension AirshipStore {
    var usagePulses: [String: UsagePulse] { Dictionary(hosts.map { ($0, UsagePulse(frames[$0])) }, uniquingKeysWith: { first, _ in first }) }
    var answeringHosts: [String] { hosts.filter { frames[$0]?.reachable != false } }
    var planAccounts: [PlanAccount] {
        UsageSummary.accounts(launchCatalog.snapshot, hosts: hosts, unreachable: Set(hosts.filter { frames[$0]?.reachable == false }))
    }
}

struct UsagePanel: View {
    @Environment(AirshipStore.self) private var store
    var board: UsageBoard
    var close: () -> Void

    var body: some View {
        UsagePopover(accounts: store.planAccounts, labels: Dictionary(store.hosts.map { ($0, store.label($0)) }, uniquingKeysWith: { first, _ in first }),
                     reading: !board.reading.isEmpty, failures: failures(board.failures, command: ["accounts", "ls"]),
                     machineHosts: store.hosts, machines: board.machines, machineReading: board.machineReading,
                     machineFailures: failures(board.machineFailures, command: ["usage"]),
                     refresh: {
                         read(force: true)
                         if !board.machines.isEmpty || !board.machineFailures.isEmpty { board.readMachines(runner: store.cli, hosts: store.answeringHosts, force: true) }
                     },
                     manage: { close(); store.settingsTab = "Accounts"; store.settingsOpen = true },
                     expand: { board.readMachines(runner: store.cli, hosts: store.answeringHosts) })
            .task { read(force: false) }
    }

    private func read(force: Bool) { board.readAccounts(runner: store.cli, catalog: store.launchCatalog, hosts: store.answeringHosts, force: force) }

    private func failures(_ envelopes: [String: Envelope], command: [String]) -> [UsageFailure] {
        store.hosts.compactMap { host in
            guard let envelope = envelopes[host] else { return nil }
            return UsageFailure(host: host, message: envelope.error?.message ?? "The machine sent no usage data",
                                hint: envelope.error?.hint ?? "Check that the Airship service is running there, then refresh.",
                                command: "airship " + Shell.join(CLIArgs.full(command, host: host)))
        }
    }
}

struct UsageFailure: Identifiable, Equatable {
    var host: String
    var message: String
    var hint: String?
    var command: String
    var id: String { host }
}

struct UsagePopover: View {
    var accounts: [PlanAccount]
    var labels: [String: String] = [:]
    var reading = false
    var failures: [UsageFailure] = []
    var machineHosts: [String] = []
    var machines: [String: HostUsage] = [:]
    var machineReading: Set<String> = []
    var machineFailures: [UsageFailure] = []
    var refresh: (() -> Void)? = nil
    var manage: (() -> Void)? = nil
    var expand: (() -> Void)? = nil
    @State private var machinesOpen = false

    init(accounts: [PlanAccount], labels: [String: String] = [:], reading: Bool = false, failures: [UsageFailure] = [], machineHosts: [String] = [],
         machines: [String: HostUsage] = [:], machineReading: Set<String> = [], machineFailures: [UsageFailure] = [],
         refresh: (() -> Void)? = nil, manage: (() -> Void)? = nil, expand: (() -> Void)? = nil) {
        self.accounts = accounts; self.labels = labels; self.reading = reading; self.failures = failures; self.machineHosts = machineHosts
        self.machines = machines; self.machineReading = machineReading; self.machineFailures = machineFailures
        self.refresh = refresh; self.manage = manage; self.expand = expand
    }

    init(hosts: [HostUsage]) {
        self.init(accounts: UsageSummary.accounts(hosts), machineHosts: hosts.compactMap(\.id),
                  machines: Dictionary(hosts.compactMap { host in host.id.map { ($0, host) } }, uniquingKeysWith: { first, _ in first }))
        _machinesOpen = State(initialValue: true)
    }

    private var grouped: [(host: String, rows: [PlanAccount])] {
        var order: [String] = []
        var rows: [String: [PlanAccount]] = [:]
        for account in accounts {
            if rows[account.host] == nil { order.append(account.host) }
            rows[account.host, default: []].append(account)
        }
        return order.map { ($0, rows[$0] ?? []) }
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Space.x12) {
                HStack(spacing: Space.x8) {
                    Text("Plan usage").textStyle(.heading).foregroundStyle(P.text)
                    Spacer(minLength: Space.x8)
                    if reading { ASpinner(size: 10, color: P.text3) }
                    if let refresh { AButton("Refresh", kind: .quiet, size: .sm, help: "Read every account's limits again", action: refresh) }
                }
                TimelineView(.periodic(from: .now, by: 30)) { context in
                    let now = context.date.timeIntervalSince1970
                    VStack(alignment: .leading, spacing: Space.x12) {
                        ForEach(grouped, id: \.host) { group in
                            if grouped.count > 1 { Text(labels[group.host] ?? group.host).textStyle(.micro).foregroundStyle(P.text3) }
                            ForEach(group.rows) { account in
                                UsageAccountCard(account: account, machine: labels[account.host] ?? account.host, now: now, manage: manage)
                            }
                        }
                    }
                }
                if accounts.isEmpty {
                    if reading { LoadingBlock(rows: [0.5, 0.9, 0.7], inset: false) }
                    else if failures.isEmpty {
                        Text("No signed-in accounts reported yet.").textStyle(.small).foregroundStyle(P.text2)
                        if let manage { AButton("Accounts…", kind: .secondary, size: .sm, help: "Add or sign in to a Claude Code or Codex account", action: manage) }
                    }
                }
                ForEach(failures) { failure in
                    ErrorBlock(message: (labels[failure.host] ?? failure.host) + ": " + failure.message, hint: failure.hint, command: failure.command, retry: refresh)
                }
                if !machineHosts.isEmpty {
                    Hairline()
                    ADisclosure("Token spend by machine", inset: Space.x24, isExpanded: $machinesOpen) {
                        VStack(alignment: .leading, spacing: Space.x12) {
                            ForEach(machineHosts, id: \.self) { host in
                                UsageMachineRow(label: labels[host] ?? host, usage: machines[host], reading: machineReading.contains(host),
                                                failure: machineFailures.first { $0.host == host }, retry: refresh)
                            }
                            Text("Tokens counted from the Airship sessions each machine still keeps.").textStyle(.caption).foregroundStyle(P.text3)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        .padding(.top, Space.x6)
                    }
                }
            }
            .padding(Space.x16)
        }
        .frame(width: Space.scaled(340))
        .frame(maxHeight: Space.scaled(520))
        .modifier(APopoverChrome())
        .onChange(of: machinesOpen) { _, open in if open { expand?() } }
    }
}

struct UsageAccountCard: View {
    var account: PlanAccount
    var machine: String
    var now: Double
    var manage: (() -> Void)?

    var body: some View {
        let note = account.note(at: now)
        VStack(alignment: .leading, spacing: Space.x8) {
            HStack(spacing: Space.x6) {
                ProviderLogo(brand: ComposerLabels.brand(account.runtime))
                Text(RuntimeName.label(account.runtime)).textStyle(.bodyMedium).foregroundStyle(P.text).lineLimit(1)
                Text(account.name).textStyle(.small).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle)
                Spacer(minLength: Space.x6)
                if note == .signedOut { AChip("Signed out", tone: .warn) }
                else if note == .exhausted { AChip("Limit reached", tone: .bad) }
                else if let plan = account.plan { AChip(plan) }
            }
            if let email = account.email, !email.isEmpty {
                Text(note == .signedOut || note == .exhausted ? [email, account.plan].compactMap { $0 }.joined(separator: " · ") : email)
                    .textStyle(.caption).foregroundStyle(P.text3).lineLimit(1).truncationMode(.middle).textSelection(.enabled)
            }
            ForEach(account.windows) { window in UsageWindowRow(window: window, now: now) }
            if let hint = account.hint(at: now, machine: machine) {
                HStack(alignment: .firstTextBaseline, spacing: Space.x8) {
                    Text(hint).textStyle(.caption).foregroundStyle(note == .exhausted ? P.badFg : P.text2).fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 0)
                    if note == .signedOut, let manage { AButton("Sign in…", kind: .secondary, size: .sm, help: "Open Settings, Accounts", action: manage) }
                }
            }
        }
        .padding(Space.cardPad)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(P.surface, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
        .stroked(P.border, radius: Radius.r3)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(RuntimeName.label(account.runtime) + " account " + account.name + " on " + machine)
    }
}

struct UsageWindowRow: View {
    var window: PlanWindow
    var now: Double

    var body: some View {
        let phase = window.phase(at: now)
        let percent = window.percent(at: now)
        VStack(alignment: .leading, spacing: Space.x4) {
            HStack(alignment: .firstTextBaseline, spacing: Space.x8) {
                Text(window.label).textStyle(.small).foregroundStyle(P.text)
                Text(window.detail(at: now)).textStyle(.caption).foregroundStyle(P.text3).lineLimit(1)
                Spacer(minLength: Space.x4)
                Text(percent.map { "\(Int($0.rounded()))%" } ?? "–").textStyle(.small).foregroundStyle(phase == .current ? P.text : P.text2).monospacedDigit()
            }
            UsageBar(percent: percent ?? 0, dimmed: phase != .current)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(window.label + " limit")
        .accessibilityValue((percent.map { "\(Int($0.rounded())) percent used" } ?? "unknown") + ", " + window.detail(at: now))
    }
}

struct UsageBar: View {
    var percent: Double
    var dimmed = false

    var body: some View {
        let share = min(max(percent / 100, 0), 1)
        GeometryReader { geometry in
            ZStack(alignment: .leading) {
                Capsule().fill(P.inset)
                if share > 0 {
                    Capsule().fill(share >= 0.9 ? P.badDot : share >= 0.7 ? P.warnDot : P.accent)
                        .frame(width: max(Space.x4, geometry.size.width * share))
                        .opacity(dimmed ? 0.45 : 1)
                }
            }
        }
        .frame(height: Space.x4)
        .accessibilityHidden(true)
    }
}

struct UsageMachineRow: View {
    var label: String
    var usage: HostUsage?
    var reading: Bool
    var failure: UsageFailure?
    var retry: (() -> Void)?

    var body: some View {
        VStack(alignment: .leading, spacing: Space.x4) {
            HStack(spacing: Space.x8) {
                Text(label).textStyle(.small).foregroundStyle(P.text).lineLimit(1)
                Spacer(minLength: Space.x8)
                if reading { ASpinner(size: 10, color: P.text3) }
                Text(total).textStyle(.small).foregroundStyle(P.text2).monospacedDigit()
            }
            ForEach(Array((usage?.units ?? []).sorted { ($0.tokens ?? 0) > ($1.tokens ?? 0) }.prefix(6).enumerated()), id: \.offset) { _, unit in
                HStack(spacing: Space.x8) {
                    Text([unit.unit, unit.runtime.map { RuntimeName.label($0) }].compactMap { $0 }.joined(separator: " · ")).lineLimit(1).truncationMode(.middle)
                    Spacer(minLength: Space.x8)
                    Text(unit.tokens.map { $0.formatted() } ?? "–").monospacedDigit()
                }
                .textStyle(.caption).foregroundStyle(P.text3)
            }
            if let failure { ErrorBlock(message: failure.message, hint: failure.hint, command: failure.command, retry: retry) }
        }
    }

    private var total: String {
        guard let usage else { return reading ? "Reading…" : failure == nil ? "Not read yet" : "Unavailable" }
        guard let tokens = usage.tokens else { return "No sessions counted" }
        return tokens.formatted() + " tokens" + (usage.tokens_complete == true ? "" : " · partial")
    }
}
