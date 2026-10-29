import SwiftUI

struct UsageIndicator: View {
    @Environment(AirshipStore.self) private var store
    @State private var showing = false

    var body: some View {
        let date = Date()
        let accounts = store.hosts.filter { !store.isStale($0) }.flatMap { store.frames[$0]?.usage?.accounts ?? [] }
        let partial = accounts.isEmpty || store.hosts.contains { store.frames[$0]?.usage == nil || store.isStale($0) }
            || accounts.contains { ($0.windows ?? []).isEmpty || ($0.windows ?? []).contains { $0.currentPercent(at: date) == nil } }
        let values = store.hosts.filter { !store.isStale($0) }.flatMap { store.frames[$0]?.usage?.accounts ?? [] }
            .flatMap { $0.windows ?? [] }.compactMap { $0.currentPercent(at: date) }
        let maximum = values.max()
        HStack(spacing: 4) {
            if maximum.map({ $0 >= 90 }) == true {
                Circle().fill(P.warnDot).frame(width: 6, height: 6).accessibilityLabel("Near plan limit")
            }
            AButton(maximum.map { "Usage · \(Int($0))%\(partial ? " · partial" : "")" } ?? "Usage · unknown", kind: .quiet, size: .sm, key: Shortcuts.key(.usage),
                help: "Plan limits and Airship token spend for each machine and account") { showing = true }
        }
            .monospacedDigit()
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 16).padding(.vertical, 8)
            .popover(isPresented: $showing, arrowEdge: .top) {
                UsagePopover(hosts: store.hosts.compactMap { host in
                    guard var usage = store.frames[host]?.usage else { return HostUsage(id: host) }
                    if store.isStale(host) {
                        usage.accounts = usage.accounts?.map { account in
                            var account = account
                            account.windows = account.windows?.map { window in var window = window; window.freshness = "stale"; return window }
                            return account
                        }
                    }
                    return usage
                })
            }
    }
}

/// Anchored to the sidebar-footer Usage button; Esc or a click outside closes it.
struct UsagePopover: View {
    var hosts: [HostUsage]

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Usage").textStyle(.heading)
                    Text("Local plan snapshots and tokens from retained Airship sessions.")
                        .textStyle(.caption).foregroundStyle(P.text2)
                }
                if hosts.isEmpty { Text("No usage data yet").foregroundStyle(P.text2) }
                ForEach(Array(hosts.enumerated()), id: \.offset) { _, host in
                    VStack(alignment: .leading, spacing: 12) {
                        HStack {
                            Text(host.id ?? "Machine").textStyle(.heading)
                            Spacer()
                            Text(host.tokens.map { "\($0.formatted()) tokens\(host.tokens_complete == true ? "" : " · partial")" } ?? "Tokens unknown")
                                .textStyle(.caption).foregroundStyle(P.text2).monospacedDigit()
                        }
                        if (host.accounts ?? []).isEmpty {
                            Text("Plan limits unknown · no local limit snapshot").textStyle(.small).foregroundStyle(P.text2)
                        }
                        ForEach(Array((host.accounts ?? []).enumerated()), id: \.offset) { _, account in
                            VStack(alignment: .leading, spacing: 8) {
                                Text("\(account.runtime ?? "Runtime") · \(account.plan ?? "Plan unknown")").textStyle(.bodyMedium)
                                Text(account.account ?? "Account unknown").textStyle(.caption).foregroundStyle(P.text2).textSelection(.enabled)
                                if (account.windows ?? []).isEmpty {
                                    Text("Plan limits unknown · no local limit snapshot").textStyle(.small).foregroundStyle(P.text2)
                                }
                                ForEach(Array((account.windows ?? []).enumerated()), id: \.offset) { _, window in UsageWindowRow(window: window) }
                            }
                        }
                        DisclosureGroup("Token spend by session") {
                            ForEach(Array((host.units ?? []).enumerated()), id: \.offset) { _, unit in
                                HStack {
                                    Text("\(unit.unit ?? "Unit") · \(unit.runtime ?? "Runtime")").lineLimit(1)
                                    Spacer()
                                    Text(unit.tokens.map { $0.formatted() } ?? "Unknown").monospacedDigit()
                                }.textStyle(.small).foregroundStyle(P.text2)
                            }
                        }
                        Hairline()
                    }
                }
            }
            .padding(16)
        }
        .frame(width: 360)
        .frame(maxHeight: 520)
        .modifier(APopoverChrome())
    }
}

struct UsageWindowRow: View {
    var window: UsageWindow

    var body: some View {
        TimelineView(.periodic(from: .now, by: 60)) { context in
            let percent = window.currentPercent(at: context.date)
            let reported = window.reported_used_percent.flatMap { $0.isFinite && (0...100).contains($0) ? $0 : nil }
            let resetPassed = window.resets_at.map { $0 <= context.date.timeIntervalSince1970 } ?? false
            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text(window.label)
                    Spacer()
                    Text(percent.map { "\(Int($0))% used" } ?? "Unknown").monospacedDigit()
                }.textStyle(.small)
                if let percent {
                    ProgressView(value: percent, total: 100).progressViewStyle(.linear)
                        .tint(percent >= 90 ? P.warnFg : P.accent)
                        .accessibilityLabel("\(window.label) plan usage")
                        .accessibilityValue("\(Int(percent)) percent used")
                } else if let reported {
                    Text("Last reported \(Int(reported))% · \(resetPassed ? "reset passed; awaiting update" : "stale snapshot")")
                        .textStyle(.caption).foregroundStyle(P.text2)
                }
                if let reset = window.resets_at {
                    let date = Date(timeIntervalSince1970: reset)
                    HStack {
                        if !resetPassed { Text("Resets \(date, style: .relative)") }
                        Text(date.formatted(date: .abbreviated, time: .shortened))
                    }.textStyle(.caption).foregroundStyle(P.text2).monospacedDigit()
                } else { Text("Reset unknown").textStyle(.caption).foregroundStyle(P.text2) }
                if let observed = window.observed_at {
                    Text("Observed \(Date(timeIntervalSince1970: observed).formatted(date: .abbreviated, time: .shortened))")
                        .textStyle(.caption).foregroundStyle(P.text3)
                }
            }
        }
    }
}
