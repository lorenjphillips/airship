import AirshipMobileCore
import SwiftUI

@MainActor
struct UsageView: View {
    private struct RefreshKey: Equatable {
        let host: String
        let features: Set<MobileCapability>
        let reachable: Bool
    }

    let store: MobileStore
    @State private var selection = ""

    var body: some View {
        let hosts = store.reportHosts
        let host = hosts.contains(selection) ? selection : hosts.first ?? ""
        let availability = store.reportAvailability(host)
        let refresh = RefreshKey(host: host, features: store.reportFeatures,
                                 reachable: store.phase == .online && store.host(host)?.acceptsWrites == true)
        NavigationStack {
            List {
                if hosts.isEmpty {
                    Text("No hosts to show")
                } else if availability == .unsupported {
                    Text("Ask the controller operator to enable usage or providers on the mobile bridge.")
                } else {
                    Picker("Host", selection: Binding(get: { host }, set: { selection = $0 })) {
                        ForEach(hosts, id: \.self) { id in
                            Text(store.host(id)?.label.map { "\($0) (\(id))" } ?? id).tag(id)
                        }
                    }
                    Button(availability == .loading ? "Refreshing…" : "Refresh this host") {
                        Task { await store.refreshReport(host) }
                    }
                    .disabled(!store.canRefreshReport(host))
                    if availability == .idle && !store.canRefreshReport(host) { Text("Other reads in progress. Refresh shortly.") }
                    if availability == .stale { Text("Host unavailable. Saved readings may be stale.") }
                    if let report = store.reports[host] { sections(report) }
                }
            }
            .task(id: refresh) {
                if refresh.reachable { await store.refreshReport(refresh.host) }
            }
            .id(host)
            .navigationTitle("Usage")
        }
    }

    @ViewBuilder
    private func sections(_ report: UsageReport) -> some View {
        ForEach(report.issues, id: \.self) { Text($0).foregroundStyle(.secondary) }
        if let accounts = report.accounts {
            Section("Plan limits") {
                if accounts.isEmpty { Text("No accounts") }
                ForEach(Array(accounts.enumerated()), id: \.offset) { _, account in
                    TimelineView(.periodic(from: .now, by: 30)) { clock in
                        limits(account, at: clock.date)
                    }
                }
            }
        }
        if let spend = report.spend {
            Section("Token spend") {
                Text(spend)
                Text("Includes work before a move or resume. Billing may differ.").font(.footnote)
            }
        }
        if !store.capabilities.contains(.usage) { Text("Usage disabled on this bridge") }
        if !store.capabilities.contains(.providers) { Text("BYOM disabled on this bridge") }
        if let providers = report.providers {
            Section("Bring your own model") {
                if providers.isEmpty { Text("No providers configured") }
                ForEach(Array(providers.enumerated()), id: \.offset) { _, provider in
                    DisclosureGroup {
                        ForEach(Array(provider.choices.enumerated()), id: \.offset) { _, choice in
                            Text(choice).textSelection(.enabled)
                        }
                    } label: {
                        VStack(alignment: .leading) {
                            Text(provider.title).font(.headline)
                            Text(provider.status)
                        }
                    }
                    .disabled(provider.choices.isEmpty)
                }
                Text("Key presence and cached models only. Manage keys on this host.").font(.footnote)
            }
        }
    }

    private func limits(_ account: UsageAccount, at now: Date) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(account.title).font(.headline)
            Text(account.status(at: now))
            ForEach(Array(account.limits.enumerated()), id: \.offset) { _, window in
                let reading = window.reading(at: now)
                let label = window.id + " · " + reading.phase.rawValue
                if let used = reading.percent {
                    let percent = used.formatted(.number.precision(.fractionLength(0...2))) + "% used"
                    ProgressView(value: used, total: 100) { Text(label + " · " + percent) }
                        .accessibilityLabel(account.title + " · " + label)
                        .accessibilityValue(percent)
                } else { Text(label) }
                if let reset = window.reset {
                    Text("Reset time \(reset.formatted())").font(.footnote)
                }
            }
        }
    }
}
