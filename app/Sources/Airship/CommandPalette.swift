import SwiftUI

/// The leading 16 pt mark of a palette row (system.md §3.18).
enum PaletteMark {
    case none, plus, info, status(ActivityInfo), permission(String?), decision, dialog
}

struct PaletteCommand: Identifiable {
    let id: String
    var group: String
    let title: String
    var subtitle: String? = nil
    var keywords = ""
    var searchOnly = false
    /// The key cap shown at the right, written as the cap reads ("⌥⌘P"); the chord itself is routed elsewhere.
    var key: String? = nil
    var mark: PaletteMark = .none
    var destructive = false
    let run: () -> Void
}

enum PaletteScoring {
    static func score(_ token: String, title: String, rest: String) -> Int {
        let t = token.lowercased(), title = title.lowercased(), rest = rest.lowercased()
        if title.hasPrefix(t) { return 100 }
        if title.split(whereSeparator: { " -—·:".contains($0) }).contains(where: { $0.hasPrefix(t) }) { return 80 }
        if title.contains(t) { return 60 }
        if rest.split(whereSeparator: { " -—·:#".contains($0) }).contains(where: { $0.hasPrefix(t) }) { return 40 }
        if title.count <= 32, t.count >= 2, title.first == t.first, isSubsequence(t, of: title) { return 25 }
        return rest.contains(t) ? 15 : 0
    }
    private static func isSubsequence(_ q: String, of s: String) -> Bool {
        var it = s.makeIterator()
        return q.allSatisfy { ch in while let c = it.next() { if c == ch { return true } }; return false }
    }
}

/// Pure grouping, recents and sizing rules of the palette (testable without a store).
enum PaletteLayout {
    static let recentsKey = "paletteRecents", recentsLimit = 5, rowH: CGFloat = 32, headerH: CGFloat = Space.groupH + Space.x2, listPad: CGFloat = Space.x8
    /// Stable partition by group, groups in order of first appearance.
    static func grouped(_ rows: [PaletteCommand]) -> [PaletteCommand] {
        var order: [String] = []
        for r in rows where !order.contains(r.group) { order.append(r.group) }
        return order.flatMap { g in rows.filter { $0.group == g } }
    }
    /// Empty query: a "Recent" group of still-resolving ids first (most recent first), then the rest without those.
    static func withRecents(_ rows: [PaletteCommand], all: [PaletteCommand], recents: [String]) -> [PaletteCommand] {
        var seen = Set<String>()
        let recent: [PaletteCommand] = recents.compactMap { id in
            guard seen.insert(id).inserted, var c = all.first(where: { $0.id == id }) else { return nil }
            c.group = "Recent"; return c
        }.prefix(recentsLimit).map { $0 }
        return recent + rows.filter { !seen.contains($0.id) }
    }
    /// `id` moved to the front, de-duplicated, capped.
    static func recording(_ id: String, in recents: [String]) -> [String] { Array(([id] + recents.filter { $0 != id }).prefix(recentsLimit)) }
    static func headerCount(_ rows: [PaletteCommand]) -> Int { rows.indices.filter { $0 == 0 || rows[$0 - 1].group != rows[$0].group }.count }
    static func contentHeight(_ rows: [PaletteCommand]) -> CGFloat { CGFloat(rows.count) * rowH + CGFloat(headerCount(rows)) * headerH + listPad }
    /// min(content, available): the list scrolls past it; the footer stays outside.
    static func listHeight(content: CGFloat, available: CGFloat) -> CGFloat { min(content, max(rowH * 2, available)) }
    static func loadRecents(_ defaults: UserDefaults = .standard) -> [String] {
        guard let a = defaults.object(forKey: recentsKey) as? [Any] else { return [] }
        return a.compactMap { $0 as? String }
    }
    static func saveRecents(_ ids: [String], _ defaults: UserDefaults = .standard) {
        guard ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW"] != "1" || defaults !== UserDefaults.standard else { return }
        defaults.set(ids, forKey: recentsKey)
    }
}

/// Every action as a palette entry with its key cap (§3.18). Groups, in the order shown with an empty query:
/// CREATE · NEEDS YOU · UNITS · HOSTS · OTHER PANES · HISTORY (search only) · AIRSHIP.
@MainActor enum Palette {
    static let groups = ["Conversation", "Create", "Needs you", "Units", "Hosts", "Other Terminals", "History", "Airship"]

    static func commands(_ s: AirshipStore) -> [PaletteCommand] {
        var c: [PaletteCommand] = []
        c.append(PaletteCommand(id: "saved-drafts", group: "Conversation", title: "Saved Drafts…", keywords: "recover unsent text attachments moved closed") { ShellActions.perform(.savedDrafts, s) })
        let q = s.paletteQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        for role in s.framework.laneRoles where role.accepts(ref: q) {
            guard let name = role.name else { continue }
            c.append(PaletteCommand(id: "role-\(name)", group: "Create", title: "\(name.capitalized) \(q)", subtitle: "lane", keywords: q, mark: .plus) { s.beginNew("lane"); if let draft = s.pendingSession { draft.state.role = name; draft.state.ref = q; s.saveNewDraft(draft) } })
        }
        for (kind, id): (String, ShortcutID) in [("orchestrator", .newOrchestrator), ("lane", .newLane), ("agent", .newAgent)] {
            let key = Shortcuts.key(id)
            c.append(PaletteCommand(id: "new-\(kind)", group: "Create", title: "New \(kind)", keywords: "create start", key: key, mark: .plus) { s.beginNew(kind) })
        }
        if let draft = s.pendingSession, draft.target == nil, draft.editable {
            func choice(_ chip: String, _ value: String, label: String? = nil, mutate: @escaping (inout CreateState) -> Void) {
                c.append(PaletteCommand(id: "draft-" + chip + ":" + value, group: "Conversation", title: chip.capitalized + ": " + (label ?? value), keywords: "new draft session chip", searchOnly: true) {
                    var next = draft.state; mutate(&next); s.editDraft(draft, next)
                    NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
                })
            }
            for kind in ["orchestrator", "agent", "lane"] { choice("kind", kind) { $0.kind = kind } }
            for runtime in ["claude", "codex"] { choice("runtime", runtime, label: RuntimeName.label(runtime)) { $0.runtime = runtime } }
            for host in s.hosts { choice("host", host, label: s.label(host)) { $0.host = host } }
            var folders = [draft.state.cwd, "~"] + RecentFolders.list(host: draft.state.host, defaults: s.sessionPreferences)
            var seen = Set<String>()
            folders = folders.filter { s.folderAllowed($0, host: draft.state.host) && seen.insert($0).inserted }
            for folder in folders { choice("folder", folder) { $0.cwd = folder } }
            choice("model", "default", label: "Default") { $0.model = ModelSelection() }
            for model in draft.roster.hosts?.first(where: { $0.id == draft.state.host })?.runtimes?[draft.state.runtime]?.models ?? [] {
                guard let id = model.id else { continue }
                choice("model", (model.provider ?? "") + ":" + id, label: model.label ?? id) { $0.model = ModelSelection(model: id, provider: model.provider ?? "") }
            }
        }
        c.append(PaletteCommand(id: "add-host", group: "Create", title: "Add machine…", keywords: "host ssh remote", key: Shortcuts.key(.addHost), mark: .plus) { s.sheet = .addHost })
        for (host, decision) in s.decisions {
            guard let id = decision.id else { continue }
            // No key cap: ⌥⌘J is "Next decision", not a chord to this one (caps only name chords that run that exact command).
            c.append(PaletteCommand(id: "decision-\(id)", group: "Needs you", title: decision.question ?? id, subtitle: "\(decision.asker?.unit ?? "operator") · \(s.label(host))", keywords: "answer decision inbox", mark: .decision) { s.revealDecision(id) })
        }
        for (host, unit) in s.units where unit.blocked != nil {
            c.append(PaletteCommand(id: "dialog-\(host):\(unit.displayName)", group: "Needs you", title: "\(unit.blocked?.kindLabel ?? "Dialog") · \(unit.displayName)", subtitle: s.label(host), keywords: "dialog permission question", mark: .dialog) { s.openTerminal(host, unit.displayName) })
        }
        for (i, (host, unit)) in ShellActions.visualUnits(s).enumerated() {
            let name = unit.displayName, label = s.label(host)
            let mark = PaletteMark.status(ActivityInfo(unit.activity, reason: unit.reason, since: unit.since, runtime: unit.runtime, staleNote: s.isStale(host) ? "Host not reporting" : nil))
            c.append(PaletteCommand(id: "attach-\(host):\(name)", group: "Units", title: name, subtitle: label, keywords: "\(unit.roleName) open terminal attach \(unit.activity ?? "")", key: Shortcuts.digitKey(.unitN, i + 1), mark: mark) { s.openTerminal(host, name) })
            c.append(PaletteCommand(id: "shell-\(host):\(name)", group: "Units", title: "Open Shell — \(name)", subtitle: label, keywords: "login shell working directory", searchOnly: true) { s.openShell(host, unit.commandTarget, title: name) })
            c.append(PaletteCommand(id: "details-\(host):\(name)", group: "Units", title: "Details — \(name)", subtitle: label, searchOnly: true, key: Shortcuts.key(.details)) {
                ShellState.shared.selection = .unit(host: host, name: name)
                ShellState.shared.detailsRequest = .unit(host: host, name: name)
            })
            c.append(PaletteCommand(id: "send-\(host):\(name)", group: "Units", title: "Send message — \(name)", subtitle: label, keywords: "message prompt", searchOnly: true, key: Shortcuts.key(.sendMessage)) { s.sheet = .send(host, unit) })
            c.append(PaletteCommand(id: "restart-\(host):\(name)", group: "Units", title: "Restart — \(name)", subtitle: label, searchOnly: true, key: Shortcuts.key(.restart)) { s.perform(["restart", unit.commandTarget], host: host) })
            c.append(PaletteCommand(id: "rename-\(host):\(name)", group: "Units", title: "Rename — \(name)", subtitle: label, searchOnly: true, key: Shortcuts.key(.rename)) { s.sheet = .rename(host, unit) })
            c.append(PaletteCommand(id: "models-\(host):\(name)", group: "Units", title: "Model & context — \(name)", subtitle: label, keywords: "effort model context", searchOnly: true, key: Shortcuts.key(.modelContext)) { s.sheet = .models(host, unit) })
            if unit.caps?.refresh == true {
                c.append(PaletteCommand(id: "refresh-\(host):\(name)", group: "Units", title: "Refresh context — \(name)", subtitle: label, keywords: "handoff clear", searchOnly: true, key: Shortcuts.key(.refreshContext)) { s.perform(["refresh", unit.commandTarget], host: host) })
                c.append(PaletteCommand(id: "auto-\(host):\(name)", group: "Units", title: "Auto nudges \(unit.auto == true ? "off" : "on") — \(name)", subtitle: label, searchOnly: true, key: Shortcuts.key(.autoNudges)) { s.perform(["auto", unit.commandTarget, unit.auto == true ? "off" : "on"], host: host) })
            }
            if s.movesEnabled, unit.isDraggable, let to = s.hosts.first(where: { $0 != host }) {
                c.append(PaletteCommand(id: "move-\(host):\(name)", group: "Units", title: "Move — \(name)", subtitle: "\(label) → \(s.label(to))", searchOnly: true, key: Shortcuts.key(.move)) { s.sheet = .move(PendingMove(source: MoveSource(host: host, name: name, unitID: unit.unit_id), to: to)) })
            }
            c.append(PaletteCommand(id: "stop-\(host):\(name)", group: "Units", title: "Stop — \(name)", subtitle: label, searchOnly: true, key: Shortcuts.key(.stop), destructive: true) { UnitActions.stop(host, unit, s) })
            c.append(PaletteCommand(id: "close-\(host):\(name)", group: "Units", title: "Close to history — \(name)", subtitle: label, searchOnly: true, key: Shortcuts.key(.closeToHistory), destructive: true) { UnitActions.close(host, unit, s) })
        }
        for host in s.hosts {
            let label = s.label(host)
            c.append(PaletteCommand(id: "permissions-\(host)", group: "Hosts", title: "Permissions — \(label)", subtitle: PermissionMark.label(s.permissions(host)?.mode), keywords: "full access unattended auto ask", key: Shortcuts.key(.permissions), mark: .permission(s.permissions(host)?.mode)) { s.sheet = .permissions(host) })
            c.append(PaletteCommand(id: "doctor-\(host)", group: "Hosts", title: "Doctor — \(label)", keywords: "checks health", searchOnly: true, key: Shortcuts.key(.doctor)) {
                Task { let e = await s.action(["doctor"], host: host); s.sheet = .checks(e.data(as: CheckReport.self)?.checks ?? []) }
            })
            c.append(PaletteCommand(id: "hostmodels-\(host)", group: "Hosts", title: "Defaults — \(label)", keywords: "defaults roster", searchOnly: true, key: Shortcuts.key(.hostModels)) { s.settingsModelHost = host; s.settingsTab = "Defaults"; s.settingsOpen = true })
            c.append(PaletteCommand(id: "reap-\(host)", group: "Hosts", title: "Reap finished lanes — \(label)", keywords: "clean", searchOnly: true, key: Shortcuts.key(.reap)) { s.perform(["reap"], host: host) })
            c.append(PaletteCommand(id: "evacuate-\(host)", group: "Hosts", title: "Evacuate — \(label)", keywords: "move all", searchOnly: true, key: Shortcuts.key(.evacuate)) { s.sheet = .evacuate(host) })
            if s.inventory.first(where: { $0.id == host })?.isLocal != true {
                c.append(PaletteCommand(id: "remove-\(host)", group: "Hosts", title: "Remove host — \(label)", keywords: "forget machine", searchOnly: true, destructive: true) { s.sheet = .removeHost(host) })
            }
            for pane in s.frames[host]?.other ?? [] {
                if pane.adoptable?.in_place == true {
                    c.append(PaletteCommand(id: "adopt-\(host):\(pane.paneRef)", group: "Other Terminals", title: "Adopt — \(pane.title)", subtitle: label, searchOnly: true, key: Shortcuts.key(.sendMessage)) { s.perform(["adopt", pane.paneRef, "--in-place"], host: host) })
                }
                c.append(PaletteCommand(id: "attach-pane-\(host):\(pane.paneRef)", group: "Other Terminals", title: "Attach — \(pane.title)", subtitle: label, keywords: pane.last_line ?? "", searchOnly: true, key: Shortcuts.key(.rowPrimary)) { ShellState.shared.activate(RowID.pane(host: host, ref: pane.paneRef).key, s, focusTerminal: true) })
            }
            for e in s.frames[host]?.history ?? [] where e.isResumable {
                guard let id = e.id else { continue }
                c.append(PaletteCommand(id: "history-\(host):\(id)", group: "History", title: "Resume \(e.name ?? id)", subtitle: label, searchOnly: true, key: Shortcuts.key(.rowPrimary)) {
                    Task { let result = await s.action(["history", "resume", id], host: host); if result.succeeded { s.openTerminal(host, e.name ?? id) } }
                })
            }
        }
        for id in Shortcuts.chatCommands + [.chatMode, .focusComposer, .nextUnit, .previousUnit, .focusList, .focusTerminal, .toggleExplorer] where ShellActions.enabled(id, s) {
            let sc = Shortcuts.find(id)
            c.append(PaletteCommand(id: "action-" + id.rawValue, group: sc.scope == .chat ? "Conversation" : "Airship", title: sc.title,
                                    keywords: "chat conversation composer tool reply session chip navigation", searchOnly: true, key: sc.key) { ShellActions.perform(id, s) })
        }
        if s.terminal != nil {
            c.append(PaletteCommand(id: "reconnect", group: "Airship", title: "Reconnect terminal", key: Shortcuts.key(.reconnect), mark: .info) { s.reconnectTerminal() })
            c.append(PaletteCommand(id: "close-terminal", group: "Airship", title: "Close terminal", subtitle: "the session keeps running", key: Shortcuts.key(.close), mark: .info) { s.closeTerminal() })
        } else if !s.units.isEmpty {
            c.append(PaletteCommand(id: "show-terminal", group: "Airship", title: "Show terminal", keywords: "pane attach", searchOnly: true, key: Shortcuts.key(.toggleTerminal), mark: .info) { ShellActions.perform(.toggleTerminal, s) })
        }
        c.append(PaletteCommand(id: "refresh-status", group: "Airship", title: "Refresh status", keywords: "feed reload", searchOnly: true, key: Shortcuts.key(.reconnect), mark: .info) { s.refresh() })
        c.append(PaletteCommand(id: "settings", group: "Airship", title: "Settings", keywords: "preferences", key: Shortcuts.key(.settings), mark: .info) { ShellActions.perform(.settings, s) })
        for tab in SettingsView.panes {
            c.append(PaletteCommand(id: "settings-\(tab)", group: "Airship", title: "Settings: \(tab)", keywords: "preferences", searchOnly: true, mark: .info) { s.settingsTab = tab; s.settingsOpen = true })
        }
        c.append(PaletteCommand(id: "shortcuts", group: "Airship", title: "Keyboard shortcuts", keywords: "keys help reference", key: Shortcuts.key(.shortcuts), mark: .info) { s.sheet = .shortcuts })
        for (i, a) in Appearance.allCases.enumerated() {
            let key = Shortcuts.find(.appearance).chord.map { "\($0.mods.display)\(i + 1)" }
            c.append(PaletteCommand(id: "appearance-\(a.rawValue)", group: "Airship", title: "Appearance: \(a.label)", keywords: "theme light dark system", searchOnly: true, key: key, mark: .info) { Appearance.current = a })
        }
        c.append(PaletteCommand(id: "theme-sync", group: "Airship", title: "Theme: Sync with OS", keywords: "theme appearance automatic", searchOnly: true, mark: .info) { ThemeState.shared.choose("sync") })
        for theme in AppThemes.all {
            c.append(PaletteCommand(id: "theme-\(theme.id)", group: "Airship", title: "Theme: \(theme.name)", subtitle: theme.family,
                                    keywords: "theme appearance colors", searchOnly: true, mark: .info) { ThemeState.shared.choose(theme.id) })
        }
        for icon in AppIconManager.all {
            c.append(PaletteCommand(id: "icon-\(icon.id)", group: "Airship", title: "App icon: \(icon.name)", keywords: "dock icon", searchOnly: true, mark: .info) { AppIconManager.select(icon.id) })
        }
        c.append(PaletteCommand(id: "filter", group: "Airship", title: "Filter list", keywords: "search find narrow", searchOnly: true, key: Shortcuts.key(.filter), mark: .info) { ShellActions.perform(.filter, s) })
        if let t = s.toast, t.undo != nil {
            c.append(PaletteCommand(id: "undo-action", group: "Airship", title: t.undoLabel, keywords: "undo permissions stop close", key: Shortcuts.key(.undoAction), mark: .info) { ShellActions.perform(.undoAction, s) })
        }
        c.append(PaletteCommand(id: "tour", group: "Airship", title: "Take the Tour", keywords: "demo walkthrough help", key: Shortcuts.key(.tour)) { GuidedTour.shared.start(s) })
        if s.evacuateOffer != nil {
            c.append(PaletteCommand(id: "snooze-evacuate", group: "Airship", title: "Snooze evacuate offer", subtitle: "30 minutes", keywords: "evacuate banner dismiss later", key: Shortcuts.key(.snoozeEvacuate), mark: .info) { ShellActions.perform(.snoozeEvacuate, s) })
        }
        return c
    }

    static func results(_ s: AirshipStore) -> [PaletteCommand] {
        let q = s.paletteQuery.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let all = commands(s)
        guard !q.isEmpty else { return PaletteLayout.withRecents(all.filter { !$0.searchOnly }, all: all, recents: PaletteLayout.loadRecents()) }
        let tokens = q.split(separator: " ").map(String.init)
        let ranked = all.enumerated().compactMap { i, c -> (Int, Int, PaletteCommand)? in
            let scores = tokens.map { PaletteScoring.score($0, title: c.title, rest: (c.subtitle ?? "") + " " + c.keywords + " " + c.group) }
            guard !scores.contains(0) else { return nil }
            return (scores.reduce(0, +) + (c.id.hasPrefix("role-") ? 200 : 0), i, c)
        }.sorted { $0.0 == $1.0 ? $0.1 < $1.1 : $0.0 > $1.0 }.map(\.2)
        return PaletteLayout.grouped(ranked)
    }
    static func move(_ s: AirshipStore, _ delta: Int) { let n = results(s).count; guard n > 0 else { return }; s.paletteIndex = (s.paletteIndex + delta + n) % n }
    static func jump(_ s: AirshipStore, toEnd: Bool) { let n = results(s).count; guard n > 0 else { return }; s.paletteIndex = toEnd ? n - 1 : 0 }
    static func run(_ s: AirshipStore, keepOpen: Bool = false) {
        let rows = results(s); guard !rows.isEmpty else { return }
        let c = rows[min(s.paletteIndex, rows.count - 1)]
        if !keepOpen { s.paletteOpen = false }
        c.run()
        PaletteLayout.saveRecents(PaletteLayout.recording(c.id, in: PaletteLayout.loadRecents()))
    }
}

/// ⌘K (§3.18): width min(560, window − 32), `raised`, `r4`, `shadow.float`, over a `scrim`. Up to 8 rows of 32 h,
/// grouped under `micro` headers with an empty query, one ranked list with a query.
struct CommandPaletteView: View {
    @Environment(AirshipStore.self) var store
    @FocusState private var focused: Bool

    var body: some View {
        GeometryReader { geo in
            ZStack(alignment: .top) {
                Rectangle().fill(P.scrim).padding(.top, -Space.headerH - 4).ignoresSafeArea()
                    .contentShape(Rectangle())
                    .onTapGesture { store.paletteOpen = false }
                card(width: min(560, max(240, geo.size.width - 32)), availableHeight: geo.size.height).frame(width: min(560, max(240, geo.size.width - 32))).tourAnchor(.palettePanel)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        }
    }

    private func card(width: CGFloat, availableHeight: CGFloat) -> some View {
        @Bindable var store = store
        let rows = Palette.results(store)
        // Chrome: input 44 + 2 hairlines + footer 28; 96 stays clear of the window.
        let listH = PaletteLayout.listHeight(content: PaletteLayout.contentHeight(rows), available: GuidedTour.shared.step == 2 ? PaletteLayout.headerH + PaletteLayout.rowH * 2 + PaletteLayout.listPad : availableHeight - 96 - 44 - 28 - 2)
        let compact = width < 420
        return VStack(spacing: 0) {
            HStack(spacing: Space.x8) {
                GlyphView(glyph: .search, size: .md, color: P.text3)
                TextField("", text: $store.paletteQuery, prompt: Text("Search or type a command…").foregroundStyle(P.text3))
                    .textFieldStyle(.plain).textStyle(.search).foregroundStyle(P.text).focused($focused)
                    .onSubmit { Palette.run(store) }
                KeyCap("⎋", dim: true)
            }
            .padding(.horizontal, Space.x8).frame(height: 28)
            .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .focusRing(focused).padding(Space.x8)
            Hairline()
            if rows.isEmpty {
                Text("No matches").textStyle(.small).foregroundStyle(P.text3).frame(maxWidth: .infinity).frame(height: 80)
            } else {
                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 0) {
                            ForEach(Array(rows.enumerated()), id: \.element.id) { i, cmd in
                                if i == 0 || rows[i - 1].group != cmd.group {
                                    ASectionHeader(title: cmd.group).padding(.horizontal, Space.x12 + Space.x4).frame(height: Space.groupH, alignment: .bottomLeading).padding(.bottom, Space.x2)
                                }
                                PaletteRow(cmd: cmd, selected: i == store.paletteIndex, compact: compact) { store.paletteIndex = i; Palette.run(store) }
                                    .id(cmd.id)
                            }
                        }
                        .padding(.vertical, Space.x4)
                    }
                    .frame(height: listH)
                    .onChange(of: store.paletteIndex) { _, i in if rows.indices.contains(i) { proxy.scrollTo(rows[i].id) } }
                }
            }
            Hairline()
            HStack(spacing: Space.x12) {
                HStack(spacing: Space.x4) { KeyCap("↑"); KeyCap("↓") }
                HStack(spacing: Space.x4) { KeyCap("⏎"); Text("run") }
                if !compact { HStack(spacing: Space.x4) { KeyCap("⌘⏎"); Text("run and keep open") } }
                Spacer(minLength: 0)
                KeyCap("⎋")
            }
            .textStyle(.caption).foregroundStyle(P.text3).lineLimit(1)
            .padding(.horizontal, Space.x12).frame(height: 28)
        }
        .background(P.raised, in: RoundedRectangle(cornerRadius: Radius.r4, style: .continuous))
        .stroked(P.border, radius: Radius.r4)
        .elevation(.float)
        .transition(Motion.enter)
        .onAppear { focused = true }
        .onExitCommand { store.paletteOpen = false }
        .onChord("⌘⏎") { Palette.run(store, keepOpen: true) }
        .onChord("⌘↑") { Palette.jump(store, toEnd: false) }
        .onChord("⌘↓") { Palette.jump(store, toEnd: true) }
        .onChange(of: store.paletteQuery) { store.paletteIndex = 0 }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Command palette")
    }
}

/// One palette row (32 h): leading mark, title `body`, subtitle `caption` after "·", right: the key cap, right-aligned at the row's trailing inset.
/// Selected: `hover` fill and the accent bar. Destructive entries draw `badFg`.
struct PaletteRow: View {
    let cmd: PaletteCommand
    let selected: Bool
    var compact = false
    let run: () -> Void
    @State private var hover = false

    var body: some View {
        HStack(spacing: Space.x8) {
            mark.frame(width: 16, height: 16)
            Text(cmd.title).textStyle(.body).foregroundStyle(cmd.destructive ? P.badFg : P.text).lineLimit(1).truncationMode(.tail).layoutPriority(1)
            if !compact, let sub = cmd.subtitle, !sub.isEmpty { Text("· \(sub)").textStyle(.caption).foregroundStyle(P.text2).lineLimit(1).truncationMode(.tail) }
            Spacer(minLength: Space.x8)
            if let key = cmd.key { KeyCap(key) }
        }
        .padding(.horizontal, Space.x12)
        .frame(height: 32)
        .background(selected ? P.active : hover ? P.hover : .clear, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))

        .padding(.horizontal, Space.x4)
        .contentShape(Rectangle())
        .onHover { hover = $0 }
        .onTapGesture(perform: run)
        .help(KeyCap.help(cmd.title, cmd.key))
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(cmd.title + (cmd.subtitle.map { ", \($0)" } ?? ""))
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
    }

    @ViewBuilder private var mark: some View {
        switch cmd.mark {
        case .none: Color.clear
        case .plus: GlyphView(glyph: .plus, size: .md, color: P.text3)
        case .info: Color.clear.frame(width: 16, height: 16)
        case .status(let info): StatusGlyph(info: info)
        case .permission(let mode): PermissionMark(mode, showLabel: false)
        case .decision: ZStack { ADot(color: P.warnDot); Circle().stroke(P.warnDot, lineWidth: 1.25).frame(width: 16, height: 16) }
        case .dialog: ZStack { ADot(color: P.badDot); Circle().stroke(P.badDot, lineWidth: 1.5).frame(width: 16, height: 16) }
        }
    }
}
