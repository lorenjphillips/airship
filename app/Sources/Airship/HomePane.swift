import SwiftUI
import AppKit

/// Helpers the sidebar nav row and the Overview pane share.
enum PanelNav {
    /// Terminal-state moves the Moves strip shows (same rule as `MovesStrip`).
    @MainActor static func moveCount(_ store: AirshipStore) -> Int {
        var seen = Set<String>()
        return store.hosts.flatMap { store.frames[$0]?.moves ?? [] }.filter { m in
            guard m.isTerminal, store.matchesFilter(any: [m.unit, m.from, m.to]) else { return false }
            return m.id.map { seen.insert($0).inserted } ?? true
        }.count
    }
}

/// The content pane when no terminal is open in the split shell: the Overview of what needs you and recent
/// moves, in a column of at most 720 centred in the pane.
struct HomePane: View {
    @Environment(AirshipStore.self) var store
    @State private var shell = ShellState.shared
    @State private var trafficLights = false
    @State private var scrolled = false

    var body: some View {
        let empty = DecisionsSection.items(store).isEmpty && PanelNav.moveCount(store) == 0
        VStack(spacing: 0) {
            header
            GeometryReader { geo in
                let column = min(geo.size.width, 720)
                ScrollViewReader { proxy in
                    ScrollView {
                        VStack(alignment: .leading, spacing: 0) {
                            if let reason = store.evacuateOffer { EvacuateBanner(reason: reason).padding(.bottom, Space.sectionGap) }
                            DecisionsSection()
                            MovesStrip()
                            if empty {
                                EmptyBlock(title: "Nothing needs you", detail: "Pick a unit on the left to open its terminal, or start something new",
                                           actions: [AEmptyAction("New", key: Shortcuts.key(.new)) { ShellActions.perform(.new, store) }])
                            }
                        }
                        .environment(\.panelWidth, column)
                        .environment(\.panelHeight, geo.size.height)
                        .environment(\.aCompact, column < 360)
                        .environment(shell.panel)
                        .frame(maxWidth: 720, alignment: .leading)
                        .frame(maxWidth: .infinity, alignment: .center)
                        .padding(.top, Space.x24).padding(.bottom, Space.x24)
                    }
                    .onScrollGeometryChange(for: Bool.self) { $0.visibleRect.minY > 1 } action: { _, v in scrolled = v }
                    .onChange(of: store.focusedDecision) { _, id in focus(id, proxy) }
                    .onAppear {
                        // ⌥⌘J from a terminal detaches it first; the request is waiting when this pane appears.
                        DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) { focus(store.focusedDecision, proxy) }
                    }
                }
            }
        }
        .background(P.canvas)
        .foregroundStyle(P.text)
        .background(PanelWindowProbe(trafficLights: $trafficLights))
    }

    private func focus(_ id: String?, _ proxy: ScrollViewProxy) {
        guard let id else { return }
        withAnimation(Motion.reduced ? nil : Motion.panel) { proxy.scrollTo("decision-" + id, anchor: .top) }
        store.focusedDecision = nil
    }

    private var header: some View {
        HStack(spacing: Space.x8) {
            if shell.sidebarHidden {
                AIconButton(.sidebar, size: .md, help: "Show Sidebar  ⌃⌘S") { shell.toggleSidebar() }
            }
            Text("Overview").textStyle(.bodyMedium).foregroundStyle(P.text)
            Spacer(minLength: Space.x8)
        }
        .padding(.leading, shell.sidebarHidden && trafficLights ? 78 : Space.gutter).padding(.trailing, Space.x12)
        .frame(height: Space.headerH)
        .overlay(alignment: .bottom) { if scrolled { Hairline() } }
        .animation(Motion.hover, value: scrolled)
    }
}
