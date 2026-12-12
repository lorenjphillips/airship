import AirshipMobileCore
import SwiftUI

@main @MainActor
struct AirshipMobileApp: App {
    @State private var store = MobileStore(credentials: KeychainCredentialStore(), preferences: PhonePreferences(defaults: .standard))

    var body: some Scene {
        WindowGroup { RootView(store: store) }
    }
}

@MainActor
struct PhonePresentation: ViewModifier {
    let preferences: PhonePreferences
    @Environment(\.scenePhase) private var scenePhase

    private var scheme: ColorScheme? {
        switch preferences.appearance {
        case .system: nil
        case .light: .light
        case .dark: .dark
        }
    }

    func body(content: Content) -> some View {
        content
            .privacySensitive()
            .accessibilityHidden(scenePhase != .active)
            .overlay {
                if scenePhase != .active {
                    MobilePalette.canvas.ignoresSafeArea()
                        .overlay { AirshipLockup().accessibilityLabel("airship") }
                }
            }
            .preferredColorScheme(scheme)
    }
}

@MainActor
struct RootView: View {
    let store: MobileStore
    var demoOnLaunch = CommandLine.arguments.contains("--demo")
    @Environment(\.scenePhase) private var scenePhase
    @State private var started = false

    var body: some View {
        Group {
            if store.isEstablished { ConnectedHome(store: store).id(store.isDemo) }
            else { ConnectView(store: store) }
        }
        .tint(MobilePalette.accent)
        .background(MobilePalette.canvas)
        .modifier(PhonePresentation(preferences: store.preferences))
        .onChange(of: scenePhase, initial: true) { _, phase in
            store.setForeground(phase == .active)
        }
        .task(id: scenePhase) {
            let active = scenePhase == .active
            guard active, !started else { return }
            started = true
            if demoOnLaunch { await store.startDemo() }
            else { await store.restore() }
        }
    }
}

@MainActor
private struct ConnectedHome: View {
    @Bindable var store: MobileStore
    @State private var showConnection = false
    @State private var switching = false
    @State private var choice: NavigationChoice?
    @State private var expired = false

    var body: some View {
        TabView(selection: $store.tab) {
            SessionsView(store: store, showConnection: { showConnection = true })
                .tag(MobileTab.sessions)
                .tabItem { Label("Sessions", systemImage: "square.stack.3d.up") }
            NeedsYouView(store: store, showConnection: { showConnection = true })
                .tag(MobileTab.needs)
                .tabItem { Label("Needs you", systemImage: "tray") }
                .badge(store.needsCount)
            HistoryView(store: store)
                .tag(MobileTab.history)
                .tabItem { Label("History", systemImage: "clock.arrow.circlepath") }
            UsageView(store: store)
                .tag(MobileTab.usage)
                .tabItem { Label("Usage", systemImage: "chart.bar") }
        }
        .safeAreaInset(edge: .top, spacing: 0) {
            VStack(spacing: 0) {
                if store.phase != .online { ConnectionBanner(store: store) }
                Button {
                    expired = false
                    switching = true
                } label: {
                    HStack {
                        Label("Go to", systemImage: "magnifyingglass")
                        Spacer()
                        if expired {
                            Text("Destination unavailable")
                                .task {
                                    do { try await Task.sleep(for: .seconds(3)) }
                                    catch { return }
                                    expired = false
                                }
                        } else if let latest = store.alerts.items.first {
                            Text(latest.title).lineLimit(1)
                            Label("\(store.alerts.count)", systemImage: "bell.fill")
                                .accessibilityLabel("\(store.alerts.count) alerts")
                        }
                    }
                    .padding(.horizontal).frame(minHeight: 44).contentShape(Rectangle())
                }
            }.background(.bar)
        }
        .onChange(of: store.tab) { _, _ in expired = false }
        .sheet(isPresented: $switching, onDismiss: {
            if let choice { expired = !store.open(choice) }
            choice = nil
        }) {
            QuickNavigation(store: store) { choice = $0; switching = false }
        }
        .sheet(isPresented: $showConnection) { ConnectionView(store: store) }
    }
}

@MainActor
private struct QuickNavigation: View {
    @Bindable var store: MobileStore
    let choose: (NavigationChoice) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var query = ""

    var body: some View {
        NavigationStack {
            List {
                if query.isEmpty {
                    Section("Alerts") {
                        Toggle("In-app alerts while active", isOn: $store.alertsEnabled)
                        ForEach(store.alerts.items) { item in
                            Button("\(item.title) · \(item.host)") { choose(.alert(item.id)) }
                                .frame(minHeight: 44)
                        }
                        if store.alerts.count > 0 {
                            Button("Clear alerts") { store.clearAlerts() }
                        }
                    }
                }
                let links = store.quickLinks(matching: query)
                Section("Destinations") {
                    if links.isEmpty { ContentUnavailableView.search(text: query) }
                    ForEach(links) { link in
                        Button { choose(.link(link)) } label: {
                            VStack(alignment: .leading) {
                                Text(link.title)
                                if !link.subtitle.isEmpty {
                                    Text(link.subtitle).font(.caption).foregroundStyle(.secondary)
                                }
                            }.frame(minHeight: 44)
                        }
                    }
                }
            }
            .navigationTitle("Go to")
            .searchable(text: $query, prompt: "Host, session, decision or history")
            .toolbar { Button("Close") { dismiss() } }
        }
    }
}

#Preview("Demo") {
    RootView(store: MobileStore(credentials: PreviewCredentials(), automaticallyPoll: false), demoOnLaunch: true)
}

@MainActor
private final class PreviewCredentials: CredentialStore {
    func load() throws -> Connection? { nil }
    func save(_ connection: Connection) throws {}
    func remove() throws {}
}
