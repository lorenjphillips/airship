import SwiftUI
import AppKit
import UniformTypeIdentifiers

/// How the shell lays PanelView out: `.list` (window narrower than 820: list only, the terminal overlays it) or
/// `.sidebar` (split: the list is a sidebar beside the content pane, which carries Needs you and Moves).
enum PanelLayout { case list, sidebar }
private struct PanelLayoutKey: EnvironmentKey { static let defaultValue = PanelLayout.list }
extension EnvironmentValues {
    var panelLayout: PanelLayout { get { self[PanelLayoutKey.self] } set { self[PanelLayoutKey.self] = newValue } }
}

/// The list column (system.md §6.1): 44 pt header, the scrolling list (banners, Needs you, Moves, host sections,
/// empty state) and the 40 pt footer. Width classes: narrow < 380, regular 380–520, wide > 520.
struct PanelView: View {
    @Environment(AirshipStore.self) var store
    @State private var shell = ShellState.shared
    @State private var scrolled = false
    @State private var trafficLights = false
    @State private var newMenu = false
    @FocusState private var filterFocused: Bool
    @State private var listID = UUID()
    @State private var scrollPosition = ScrollPosition()
    @State private var visible = CGRect.zero
    @State private var contentHeight: CGFloat = 0
    @Environment(\.panelLayout) private var layout
    /// The selection token the last row reveal in this list carried (`revealRow` falls back when none arrives).
    @State private var revealedToken = -1
    private var selection: PanelSelection { shell.panel }

    var body: some View {
        GeometryReader { geo in
            let width = geo.size.width, height = geo.size.height
            VStack(spacing: 0) {
                if store.onboarding == nil { header(width: width) }
                if let step = store.onboarding { Onboarding(step: step) }
                else {
                    if shell.filterOpen { filterField(width: width) }
                    list(width: width, height: height)
                    footer(width: width)
                }
            }
            .environment(\.panelWidth, width)
            .environment(\.panelHeight, height)
            .environment(\.aCompact, width < 360)
            .environment(selection)
        }
        .background(P.sidebar)
        .foregroundStyle(P.text)
        .background(PanelWindowProbe(trafficLights: $trafficLights))
    }

    // MARK: Header

    /// The header's content tracks the list column like the footer's (§5.2), so wide windows keep one grid; the
    /// wordmark still clears the traffic lights when the column starts under them.
    private func header(width: CGFloat) -> some View {
        let leading = trafficLights ? 78 : Space.gutter
        return HStack(spacing: Space.x8) {
            if layout == .sidebar { AIconButton(.sidebar, size: .md, help: "Hide Sidebar  ⌃⌘S") { shell.toggleSidebar() } }
            PanelWordmark()
            Spacer(minLength: Space.x8)
            if !store.feedUp {
                ADot(color: P.warnDot, size: 6, pulse: true)
                    .help("Reconnecting · last frame \(lastFrame) ago · rows show their last state")
                    .accessibilityLabel("Reconnecting")
            }
            HStack(spacing: Space.x4) {
                AIconButton(.search, size: .md, help: "Search and commands  ⌘K") { store.paletteOpen = true }
                if width >= 380 { KeyCap("⌘K", dim: true) }
            }
        }
        .padding(.leading, leading).padding(.trailing, Space.x12)
        .frame(height: Space.headerH)
        .overlay(alignment: .bottom) { if scrolled || shell.filterOpen { Hairline() } }
        .animation(Motion.hover, value: scrolled)
    }

    /// ⌘F (§8.2): a field under the header that narrows unit, pane and history rows by name; esc clears and closes.
    private func filterField(width: CGFloat) -> some View {
        @Bindable var shell = shell
        return AField(text: $shell.filterText, placeholder: "Filter list", leading: .search, clearable: true)
            .focused($filterFocused)
            .onExitCommand { shell.filterText = ""; shell.filterOpen = false }
            .padding(.horizontal, Space.gutter).padding(.vertical, Space.x8)
            .transition(Motion.row)
            .onAppear { filterFocused = true }
            .onReceive(NotificationCenter.default.publisher(for: .airshipFocusFilter)) { _ in filterFocused = true }
    }

    private var lastFrame: String {
        let newest = store.lastSeen.values.max()
        let s = newest.map { Fmt.elapsed(since: $0.timeIntervalSince1970) } ?? ""
        return s.isEmpty ? "a while" : s
    }

    // MARK: List

    private func list(width: CGFloat, height: CGFloat) -> some View {
        let order = rowOrder
        return ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0, pinnedViews: height >= 560 ? [.sectionHeaders] : []) {
                    if layout == .sidebar {
                        needsYouRow
                    } else {
                        if let reason = store.evacuateOffer { EvacuateBanner(reason: reason).padding(.bottom, Space.sectionGap) }
                        DecisionsSection()
                        MovesStrip()
                    }
                    if store.hosts.isEmpty {
                        EmptyBlock(title: "No machines", detail: "Set up this Mac to start running agents", actions: [AEmptyAction("Set up this Mac") { store.onboarding = 1 }])
                    }
                    ForEach(store.hosts.filter { !store.filterActive || store.hostMatchesFilter($0) }, id: \.self) { HostSection(host: $0) }
                    if store.allHostsEmpty { emptyState }
                    if store.filterActive, !store.units.isEmpty, store.units.allSatisfy({ !store.matchesFilter($0.1.displayName) }) {
                        Text("No units match “\(shell.filterText)”").textStyle(.small).foregroundStyle(P.text3).padding(.leading, Space.textEdge).frame(height: Space.rowH1)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.top, Space.x4).padding(.bottom, Space.x16)
                // This list's scroll view is the key its rows reveal through.
                .background(ListScrollViewProbe(register: { sv in selection.revealers[ObjectIdentifier(sv)] = { rect in revealRect(rect) } },
                                                unregister: { sv in selection.revealers[ObjectIdentifier(sv)] = nil }))
            }
            .scrollPosition($scrollPosition)
            .onScrollGeometryChange(for: CGRect.self) { $0.visibleRect } action: { _, v in visible = v; scrolled = v.minY > 1 }
            .onScrollGeometryChange(for: CGFloat.self) { $0.contentSize.height } action: { _, h in contentHeight = h }
            .overlay(alignment: .bottom) {
                // A 16 pt fade over the list's foot while more content sits below the visible rect.
                if contentHeight > 0, visible.maxY < contentHeight - 1 {
                    LinearGradient(colors: [P.sidebar.opacity(0), P.sidebar], startPoint: .top, endPoint: .bottom)
                        .frame(height: Space.x16).allowsHitTesting(false).transition(.opacity)
                }
            }
            .onChange(of: store.focusedDecision) { _, id in
                if layout == .list, let id { withAnimation(Motion.reduced ? nil : Motion.panel) { proxy.scrollTo("decision-" + id, anchor: .top) }; store.focusedDecision = nil }
            }
            .onAppear { selection.scrollers[listID] = { id in revealRow(id, proxy) }; selection.order = order }
            .onDisappear { selection.scrollers[listID] = nil }
            .onChange(of: order) { _, o in selection.order = o }
        }
    }

    /// The minimal scroll that shows `rect` (scroll-content coordinates): up to its top, or down to its bottom.
    private func revealRect(_ rect: CGRect) {
        revealedToken = selection.revealToken
        let v = visible
        guard v.height > 0 else { return }
        var y: CGFloat?
        if rect.minY < v.minY { y = rect.minY } else if rect.maxY > v.maxY { y = rect.maxY - v.height }
        guard let y else { return }
        withAnimation(Motion.reduced ? nil : Motion.panel) { scrollPosition.scrollTo(y: max(0, y)) }
    }

    /// Sidebar mode's first row: the Overview pane (decisions and moves) lives in the content pane, so the
    /// sidebar carries one nav row with the decision count. Selected while no terminal is open.
    private var needsYouRow: some View {
        let count = DecisionsSection.items(store).count
        let moves = PanelNav.moveCount(store)
        return ARow(title: "Needs you", selected: store.terminal == nil, action: { if store.terminal != nil { store.closeTerminal() } }) {
            ADot(color: count > 0 ? P.warnDot : P.text3, size: 7)
        } trailing: {
            HStack(spacing: Space.x6) {
                Badge(count)
                if moves > 0 { Text(count > 0 ? " · Moves \(moves)" : "Moves \(moves)").textStyle(.caption).foregroundStyle(P.text3) }
            }
        }
        .padding(.bottom, Space.x8)
    }

    /// Brings a selected row into view. A built row reveals itself (`reveal(when:)`, through `revealRect`); when
    /// none has reported within a turn, its host section is not built yet, so the proxy scrolls that section's
    /// header to the top (the one id a lazy stack resolves, §10) and the row follows once it exists.
    private func revealRow(_ id: String, _ proxy: ScrollViewProxy) {
        guard let row = RowID(key: id) else { return }
        if case .host = row { withAnimation(Motion.reduced ? nil : Motion.panel) { proxy.scrollTo(id, anchor: .top) }; return }
        let token = selection.revealToken
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) {
            guard revealedToken != token, let host = row.host else { return }
            proxy.scrollTo(RowID.host(host).key, anchor: .top)
        }
    }

    /// Visual order of every selectable row, for ↑ ↓ across hosts (`RowID.key` strings; the filter applies).
    private var rowOrder: [String] {
        var ids: [String] = []
        for host in store.hosts {
            let status = store.frames[host]
            for role in ["orchestrator", "lane", "agent"] {
                for u in (status?.units ?? []).filter({ $0.roleName == role && store.matchesFilter($0.displayName) }).sorted(by: { $0.displayName < $1.displayName }) { ids.append(RowID.unit(host: host, name: u.displayName).key) }
            }
            for p in (status?.other ?? []).filter({ store.matchesFilter($0.title) }) { ids.append(RowID.pane(host: host, ref: p.paneRef).key) }
            for h in (status?.history ?? []).filter({ store.matchesFilter($0.name ?? $0.id ?? "") }) { if let id = h.id { ids.append(RowID.history(host: host, id: id).key) } }
        }
        return ids
    }

    private var emptyState: some View {
        let runtimeDetected = !store.doctorChecks.contains { c in ["claude", "codex"].contains { (c.id ?? "").hasPrefix($0) } && c.grade == "fail" }
        let agent = AEmptyAction("New agent", key: "⌥⌘N") { store.sheet = .new("agent") }
        let tour = AEmptyAction("Take the tour", key: Shortcuts.key(.tour)) { store.perform(["tour"]) }
        let add = AEmptyAction("Add a machine", key: "⌥⇧⌘N") { store.sheet = .addHost }
        return EmptyBlock(title: "Nothing running", detail: runtimeDetected ? "Start an agent, or take the tour with a stub runtime" : "No Claude Code or Codex found · the tour uses a stub runtime",
                          actions: runtimeDetected ? [agent, tour, add] : [tour, agent, add])
    }

    // MARK: Footer

    /// The footer keeps Settings and the unattended warning at every width: below 380 the key cap goes and the
    /// warning drops the word "host" (the count stays). Its content tracks the list column (§5.2). `+ New`
    /// does what ⌘N does (the New sheet for the last-used kind); the chevron beside it, or a right-click, picks
    /// the kind.
    private func footer(width: CGFloat) -> some View {
        HStack(spacing: Space.x8) {
            HStack(spacing: Space.x2) {
                AButton("New", kind: .secondary, size: .sm, key: width >= 380 ? Shortcuts.key(.new) : nil, help: "New…  ⌘N · right-click for a kind", glyph: .plus) { ShellActions.perform(.new, store) }
                    .contextMenu { PanelMenuItems(items: newItems) }
                AIconButton(.chevronDown, help: "Orchestrator · Lane · Agent · Add machine") { newMenu = true }
                    .popover(isPresented: $newMenu, arrowEdge: .top) { AMenu(items: newItems) { newMenu = false } }
            }
            Spacer(minLength: Space.x8)
            if store.unattendedCount > 0 {
                let n = store.unattendedCount
                let text = "\(n) \(n == 1 ? "host" : "hosts") unattended"
                APill(help: "\(text) · Settings → Hosts", action: { store.settingsTab = "Hosts"; store.settingsOpen = true }) {
                    HStack(spacing: Space.x4) {
                        ADot(color: P.warnDot, size: 6)
                        Text(width >= 380 ? text : "\(n) unattended").textStyle(.caption).foregroundStyle(P.warnFg).lineLimit(1).fixedSize()
                    }
                }
                .accessibilityLabel(text)
                // A clear gap before Settings, so the warning never reads as a badge on it.
                .padding(.trailing, Space.x8)
            }
            AButton("Settings", kind: .quiet, size: .sm, help: "Settings  ⌘,") { store.settingsOpen = true }
        }
        .padding(.horizontal, Space.x12)
        .frame(height: Space.footerH)
        .hairline(.top)
    }

    private var newItems: [AMenuItem] {
        [AMenuItem("Orchestrator", key: "⇧⌘N") { store.sheet = .new("orchestrator") },
         AMenuItem("Lane", key: "⌃⌘N") { store.sheet = .new("lane") },
         AMenuItem("Agent", key: "⌥⌘N") { store.sheet = .new("agent") },
         AMenuItem("Add machine…", key: "⌥⇧⌘N", separatorBefore: true) { store.sheet = .addHost }]
    }
}

/// Reports whether the hosting window draws traffic lights over the header (titled, not full screen), so the
/// header content can start at x = 78 (§5.1). Borderless preview windows report false.
struct PanelWindowProbe: NSViewRepresentable {
    @Binding var trafficLights: Bool
    func makeNSView(context: Context) -> NSView { let v = Probe(); v.onChange = { value in DispatchQueue.main.async { trafficLights = value } }; return v }
    func updateNSView(_ nsView: NSView, context: Context) {}

    final class Probe: NSView {
        var onChange: ((Bool) -> Void)?
        private var observers: [NSObjectProtocol] = []
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            observers.forEach { NotificationCenter.default.removeObserver($0) }; observers = []
            guard let window else { return }
            for name in [NSWindow.didEnterFullScreenNotification, NSWindow.didExitFullScreenNotification] {
                observers.append(NotificationCenter.default.addObserver(forName: name, object: window, queue: .main) { [weak self] _ in self?.report() })
            }
            report()
        }
        private func report() {
            guard let window else { return }
            let mask = window.styleMask
            onChange?(mask.contains(.titled) && !mask.contains(.fullScreen))
        }
    }
}
