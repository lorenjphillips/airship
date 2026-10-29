import AirshipMobileCore
import SwiftUI

@MainActor
struct SessionsView: View {
    let store: MobileStore
    let showConnection: () -> Void
    @State private var selection: UnitReference?

    var body: some View {
        NavigationSplitView {
            List(selection: $selection) {
                Section {
                    HStack {
                        AirshipLockup()
                        Spacer(minLength: 12)
                        Text(store.isDemo ? "Demo" : store.phase.label)
                            .font(.caption).foregroundStyle(MobilePalette.secondary)
                    }
                    if let issue = store.statusError { IssueView(issue: issue) }
                    if !store.notices.isEmpty {
                        DisclosureGroup("Server notices") {
                            ForEach(Array(store.notices.enumerated()), id: \.offset) { _, notice in
                                Text(notice).font(.subheadline).textSelection(.enabled)
                            }
                        }
                    }
                }
                .listRowBackground(MobilePalette.surface)

                ForEach(Array(store.hosts.enumerated()), id: \.offset) { _, host in
                    Section {
                        if !host.isReachable {
                            Text(host.error?.message ?? "Host unavailable")
                                .font(.subheadline).foregroundStyle(MobilePalette.warning)
                        }
                        ForEach(Array((host.units ?? []).enumerated()), id: \.offset) { _, unit in
                            if let reference = unit.reference(on: host.id ?? "") {
                                NavigationLink(value: reference) { SessionRow(unit: unit, stale: !host.isReachable) }
                            } else {
                                SessionRow(unit: unit, stale: true)
                            }
                        }
                        if host.isReachable, let units = host.units, units.isEmpty { Text("No sessions").foregroundStyle(MobilePalette.secondary) }
                    } header: {
                        VStack(alignment: .leading, spacing: 6) {
                            Text(host.displayName).font(.headline).foregroundStyle(MobilePalette.text)
                            PermissionLabel(permissions: host.permissions)
                            if let used = host.capacity?.used, let slots = host.capacity?.slots {
                                Text("\(used) of \(slots) slots").font(.caption).monospacedDigit()
                            }
                        }
                        .padding(.vertical, 4)
                        .textCase(nil)
                    }
                    .listRowBackground(MobilePalette.surface)
                }
                if store.hosts.isEmpty {
                    ContentUnavailableView("No hosts reported", systemImage: "square.stack.3d.up", description: Text("Refresh when the server is ready."))
                }
            }
            .scrollContentBackground(.hidden)
            .background(MobilePalette.sidebar)
            .navigationTitle("Sessions")
            .refreshable { await store.refresh() }
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) { ConnectionButton(action: showConnection) }
            }
        } detail: {
            NavigationStack {
                if let selection { SessionDetail(store: store, target: selection).id(selection) }
                else { ContentUnavailableView("Choose a session", systemImage: "text.bubble", description: Text("Recent output and messages appear here.")) }
            }
        }
        .navigationSplitViewStyle(.balanced)
    }
}

struct SessionRow: View {
    let unit: UnitStatus
    var stale = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(unit.displayName).font(.headline).foregroundStyle(stale ? MobilePalette.secondary : MobilePalette.text)
            ActivityLabel(unit: unit)
            if let message = unit.reason ?? unit.last_message, !message.isEmpty {
                Text(message).font(.subheadline).foregroundStyle(MobilePalette.secondary).lineLimit(2)
            }
            if stale { Text("Last known state").font(.caption).foregroundStyle(MobilePalette.warning) }
        }
        .padding(.vertical, 6)
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }
}
