import AirshipMobileCore
import SwiftUI

@main @MainActor
struct AirshipMobileApp: App {
    @State private var store = MobileStore(credentials: KeychainCredentialStore())

    var body: some Scene {
        WindowGroup { RootView(store: store) }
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
            if store.isEstablished { ConnectedHome(store: store) }
            else { ConnectView(store: store) }
        }
        .tint(MobilePalette.accent)
        .background(MobilePalette.canvas)
        .privacySensitive()
        .overlay {
            if scenePhase != .active {
                MobilePalette.canvas.ignoresSafeArea()
                    .overlay { AirshipLockup().accessibilityLabel("airship") }
            }
        }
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
    let store: MobileStore
    @State private var showConnection = false

    var body: some View {
        TabView {
            SessionsView(store: store, showConnection: { showConnection = true })
                .tabItem { Label("Sessions", systemImage: "square.stack.3d.up") }
            NeedsYouView(store: store, showConnection: { showConnection = true })
                .tabItem { Label("Needs you", systemImage: "tray") }
                .badge(store.needsCount)
            HistoryView(store: store)
                .tabItem { Label("History", systemImage: "clock.arrow.circlepath") }
            UsageView(store: store)
                .tabItem { Label("Usage", systemImage: "chart.bar") }
        }
        .safeAreaInset(edge: .top, spacing: 0) {
            if store.phase != .online { ConnectionBanner(store: store) }
        }
        .sheet(isPresented: $showConnection) { ConnectionView(store: store) }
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
