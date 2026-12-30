import Observation
import SwiftUI
import Synchronization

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
    var key: String? = nil
    var mark: PaletteMark = .none
    var destructive = false
    let run: @MainActor () -> Void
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

enum PaletteLayout {
    static let recentsKey = "paletteRecents", recentsLimit = 5, rowH: CGFloat = 32, headerH: CGFloat = Space.groupH + Space.x2, listPad: CGFloat = Space.x8
    static func grouped(_ rows: [PaletteCommand]) -> [PaletteCommand] {
        var order: [String] = []
        for r in rows where !order.contains(r.group) { order.append(r.group) }
        return order.flatMap { g in rows.filter { $0.group == g } }
    }
    static func withRecents(_ rows: [PaletteCommand], all: [PaletteCommand], recents: [String]) -> [PaletteCommand] {
        var seen = Set<String>()
        let recent: [PaletteCommand] = recents.compactMap { id in
            guard seen.insert(id).inserted, var c = all.first(where: { $0.id == id }) else { return nil }
            c.group = "Recent"; return c
        }.prefix(recentsLimit).map { $0 }
        return recent + rows.filter { !seen.contains($0.id) }
    }
    static func recording(_ id: String, in recents: [String]) -> [String] { Array(([id] + recents.filter { $0 != id }).prefix(recentsLimit)) }
    static func headerCount(_ rows: [PaletteCommand]) -> Int { rows.indices.filter { $0 == 0 || rows[$0 - 1].group != rows[$0].group }.count }
    static func contentHeight(_ rows: [PaletteCommand]) -> CGFloat { CGFloat(rows.count) * rowH + CGFloat(headerCount(rows)) * headerH + listPad }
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

extension PaletteCommand {
    @MainActor init(_ store: AirshipStore, id: String, group: String, title: String, subtitle: String? = nil,
                    keywords: String = "", searchOnly: Bool = false, key: String? = nil, mark: PaletteMark = .none,
                    destructive: Bool = false, run: @escaping @MainActor (AirshipStore) -> Void) {
        self.init(id: id, group: group, title: title, subtitle: subtitle, keywords: keywords, searchOnly: searchOnly,
                  key: key, mark: mark, destructive: destructive, run: { [weak store] in
            if let store { run(store) }
        })
    }
}

@MainActor final class PaletteSnapshot {
    final class Validity: Sendable {
        let valid = Mutex(true)
    }

    let rows: [PaletteCommand]
    fileprivate let validity: Validity

    fileprivate init(rows: [PaletteCommand], validity: Validity) {
        self.rows = rows
        self.validity = validity
    }
}

@MainActor @Observable final class PaletteResults {
    private var revision = 0
    private var recentIDs: [String]?
    @ObservationIgnored private var cached: PaletteSnapshot?

    func snapshot(_ store: AirshipStore) -> PaletteSnapshot {
        _ = revision
        if let cached, cached.validity.valid.withLock({ $0 }) { return cached }

        let validity = PaletteSnapshot.Validity()
        let rows = withObservationTracking {
            _ = store.paletteOpen
            let query = store.paletteQuery.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            let all = Palette.commands(store)
            if query.isEmpty {
                return PaletteLayout.withRecents(all.filter { !$0.searchOnly }, all: all, recents: recents(store))
            }
            return Palette.rank(all, query: query)
        } onChange: { [weak self, weak validity] in
            guard let validity else { return }
            validity.valid.withLock { $0 = false }
            Task { @MainActor [weak self] in self?.revision += 1 }
        }
        let snapshot = PaletteSnapshot(rows: rows, validity: validity)
        cached = snapshot
        return snapshot
    }

    private func recents(_ store: AirshipStore) -> [String] {
        recentIDs ?? (store.mock ? [] : PaletteLayout.loadRecents(store.sessionPreferences))
    }

    func record(_ id: String, _ store: AirshipStore) {
        let current = recents(store)
        let updated = PaletteLayout.recording(id, in: current)
        guard updated != current else { return }
        recentIDs = updated
        if !store.mock { PaletteLayout.saveRecents(updated, store.sessionPreferences) }
    }
}

@MainActor enum Palette {
    static let groups = ["Conversation", "Create", "Needs you", "Units", "Hosts", "Other Terminals", "History", "Airship"]

    static func commands(_ s: AirshipStore) -> [PaletteCommand] {
        var c: [PaletteCommand] = []
        c.append(PaletteCommand(s, id: "saved-drafts", group: "Conversation", title: "Saved Drafts…", keywords: "recover unsent text attachments moved closed") { s in ShellActions.perform(.savedDrafts, s) })
        let q = s.paletteQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        for role in s.framework.laneRoles where role.accepts(ref: q) {
            guard let name = role.name else { continue }
            c.append(PaletteCommand(s, id: "role-\(name)", group: "Create", title: "\(name.capitalized) \(q)", subtitle: "lane", keywords: q, mark: .plus) { s in
                s.beginNew(lane: true); s.pendingSession?.lane = LaneChoice(role: name, ref: q)
            })
        }
        c.append(PaletteCommand(s, id: "new-thread", group: "Create", title: "New thread", keywords: "create start session orchestrator agent", key: Shortcuts.key(.new), mark: .plus) { s in s.beginNew() })
        c.append(PaletteCommand(s, id: "new-lane", group: "Create", title: "Start as lane…", keywords: "create start framework role", mark: .plus) { s in s.beginNew(lane: true) })
        let index = s.projectIndex
        for entry in q.isEmpty ? index.recents(limit: 3) : index.search(q, limit: 5) {
            guard let host = entry.host, let path = entry.path, s.launchCatalog.snapshot.host(host)?.isReachable != false else { continue }
            c.append(PaletteCommand(s, id: "new-in-\(host):\(path)", group: "Create", title: "New thread in " + (entry.name ?? ProjectPath.name(path)),
                                    subtitle: s.label(host) + " · " + ProjectPath.abbreviated(path), keywords: q + " project folder", mark: .plus) { s in s.beginNew(host: host, folder: path) })
        }
        c.append(PaletteCommand(s, id: "add-host", group: "Create", title: "Add machine…", keywords: "host ssh remote", key: Shortcuts.key(.addHost), mark: .plus) { s in s.sheet = .addHost })
        for (host, decision) in s.decisions {
            guard let id = decision.id else { continue }
            c.append(PaletteCommand(s, id: "decision-\(id)", group: "Needs you", title: decision.question ?? id, subtitle: "\(decision.asker?.unit ?? "operator") · \(s.label(host))", keywords: "answer decision inbox", mark: .decision) { s in s.revealDecision(id) })
        }
        for (host, unit) in s.units where unit.blocked != nil {
            c.append(PaletteCommand(s, id: "dialog-\(host):\(unit.displayName)", group: "Needs you", title: "\(unit.blocked?.kindLabel ?? "Dialog") · \(unit.visibleTitle)", subtitle: s.label(host), keywords: "dialog permission question", mark: .dialog) { s in s.openTerminal(host, unit.displayName) })
        }
        let digits = Dictionary(ShellActions.visualUnits(s).enumerated().map { i, row in
            (RowID.unit(host: row.0, name: row.1.displayName).key, i + 1)
        }, uniquingKeysWith: { first, _ in first })
        let hosts = s.hosts
        let shownHosts = Set(hosts.filter { !s.filterActive || s.hostMatchesFilter($0) })
        let units = hosts.flatMap { host in
            let tree = SidebarTree.tree(host, s)
            return tree.rows(expanded: Set(tree.units.map(\.key) + [tree.lanesKey]))
        }
        for row in units {
            let host = row.host, unit = row.unit
            let home = s.laneRoll.homes[row.key] ?? host
            let number = shownHosts.contains(home) ? digits[RowID.unit(host: host, name: unit.displayName).key] : nil
            let digit = number.flatMap { Shortcuts.digitKey(.unitN, $0) }
            let name = unit.displayName, label = s.label(host) + " · " + unit.displayName
            let mark = PaletteMark.status(ActivityInfo(unit.activity, reason: unit.reason, since: unit.since, runtime: unit.runtime, staleNote: s.isStale(host) ? "Host not reporting" : nil))
            c.append(PaletteCommand(s, id: "attach-\(host):\(name)", group: "Units", title: unit.visibleTitle, subtitle: label, keywords: "\(unit.roleName) open terminal attach \(unit.activity ?? "")", key: digit, mark: mark) { s in s.openTerminal(host, name) })
            c.append(PaletteCommand(s, id: "shell-\(host):\(name)", group: "Units", title: "Open Shell — \(unit.visibleTitle)", subtitle: label, keywords: "login shell working directory", searchOnly: true) { s in s.openShell(host, unit.commandTarget, title: name) })
            c.append(PaletteCommand(s, id: "details-\(host):\(name)", group: "Units", title: "Details — \(unit.visibleTitle)", subtitle: label, searchOnly: true, key: Shortcuts.key(.details)) { s in
                ShellState.shared.selection = .unit(host: host, name: name)
                ShellState.shared.detailsRequest = .unit(host: host, name: name)
            })
            c.append(PaletteCommand(s, id: "send-\(host):\(name)", group: "Units", title: "Send message — \(unit.visibleTitle)", subtitle: label, keywords: "message prompt", searchOnly: true, key: Shortcuts.key(.sendMessage)) { s in s.sheet = .send(host, unit) })
            c.append(PaletteCommand(s, id: "restart-\(host):\(name)", group: "Units", title: "Restart — \(unit.visibleTitle)", subtitle: label, searchOnly: true, key: Shortcuts.key(.restart)) { s in s.perform(["restart", unit.commandTarget], host: host) })
            c.append(PaletteCommand(s, id: "rename-\(host):\(name)", group: "Units", title: "Rename — \(unit.visibleTitle)", subtitle: label, searchOnly: true, key: Shortcuts.key(.rename)) { s in s.sheet = .rename(host, unit) })
            c.append(PaletteCommand(s, id: "models-\(host):\(name)", group: "Units", title: "Model — \(unit.visibleTitle)", subtitle: label, keywords: "effort model account", searchOnly: true, key: Shortcuts.key(.modelContext)) { s in s.showModelPicker(host, unit) })
            if unit.caps?.refresh == true {
                c.append(PaletteCommand(s, id: "refresh-\(host):\(name)", group: "Units", title: "Refresh context — \(unit.visibleTitle)", subtitle: label, keywords: "handoff clear", searchOnly: true, key: Shortcuts.key(.refreshContext)) { s in s.perform(["refresh", unit.commandTarget], host: host) })
            }
            if unit.caps?.canToggleAuto == true {
                c.append(PaletteCommand(s, id: "auto-\(host):\(name)", group: "Units", title: "Auto nudges \(unit.auto == true ? "off" : "on") — \(unit.visibleTitle)", subtitle: label, searchOnly: true, key: Shortcuts.key(.autoNudges)) { s in s.perform(["auto", unit.commandTarget, unit.auto == true ? "off" : "on"], host: host) })
            }
            if s.movesEnabled, unit.isDraggable, let to = s.hosts.first(where: { $0 != host }) {
                c.append(PaletteCommand(s, id: "move-\(host):\(name)", group: "Units", title: "Move — \(name)", subtitle: "\(label) → \(s.label(to))", searchOnly: true, key: Shortcuts.key(.move)) { s in s.sheet = .move(PendingMove(source: MoveSource(host: host, name: name, unitID: unit.unit_id), to: to)) })
            }
            c.append(PaletteCommand(s, id: "stop-\(host):\(name)", group: "Units", title: "Stop — \(unit.visibleTitle)", subtitle: label, searchOnly: true, key: Shortcuts.key(.stop), destructive: true) { s in UnitActions.stop(host, unit, s) })
            c.append(PaletteCommand(s, id: "close-\(host):\(name)", group: "Units", title: "Close to history — \(unit.visibleTitle)", subtitle: label, searchOnly: true, key: Shortcuts.key(.closeToHistory), destructive: true) { s in UnitActions.close(host, unit, s) })
        }
        for host in s.hosts {
            let label = s.label(host)
            if s.threadBlock(host) == nil {
                c.append(PaletteCommand(s, id: "new-on-\(host)", group: "Create", title: "New thread on " + label, keywords: "create start machine host \(host)", searchOnly: true, mark: .plus) { s in s.beginNew(host: host) })
            }
            c.append(PaletteCommand(s, id: "permissions-\(host)", group: "Hosts", title: "Permissions — \(label)", subtitle: PermissionMark.label(s.permissions(host)?.mode), keywords: "full access unattended auto ask", key: Shortcuts.key(.permissions), mark: .permission(s.permissions(host)?.mode)) { s in s.sheet = .permissions(host) })
            c.append(PaletteCommand(s, id: "rename-host-\(host)", group: "Hosts", title: "Rename machine — \(label)", keywords: "label display name host \(host)", searchOnly: true) { s in s.sheet = .renameHost(host) })
            c.append(PaletteCommand(s, id: "doctor-\(host)", group: "Hosts", title: "Doctor — \(label)", keywords: "checks health", searchOnly: true, key: Shortcuts.key(.doctor)) { s in
                Task { let e = await s.action(["doctor"], host: host); s.sheet = .checks(e.data(as: CheckReport.self)?.checks ?? []) }
            })
            c.append(PaletteCommand(s, id: "hostmodels-\(host)", group: "Hosts", title: "Defaults — \(label)", keywords: "defaults roster", searchOnly: true, key: Shortcuts.key(.hostModels)) { s in s.settingsModelHost = host; s.settingsTab = "Defaults"; s.settingsOpen = true })
            c.append(PaletteCommand(s, id: "reap-\(host)", group: "Hosts", title: "Reap finished lanes — \(label)", keywords: "clean", searchOnly: true, key: Shortcuts.key(.reap)) { s in s.perform(["reap"], host: host) })
            c.append(PaletteCommand(s, id: "evacuate-\(host)", group: "Hosts", title: "Evacuate — \(label)", keywords: "move all", searchOnly: true, key: Shortcuts.key(.evacuate)) { s in s.sheet = .evacuate(host) })
            if s.inventory.first(where: { $0.id == host })?.isLocal != true {
                c.append(PaletteCommand(s, id: "remove-\(host)", group: "Hosts", title: "Remove host — \(label)", keywords: "forget machine", searchOnly: true, destructive: true) { s in s.sheet = .removeHost(host) })
            }
            for pane in s.frames[host]?.other ?? [] {
                if pane.adoptable?.in_place == true {
                    c.append(PaletteCommand(s, id: "adopt-\(host):\(pane.paneRef)", group: "Other Terminals", title: "Adopt — \(pane.title)", subtitle: label, searchOnly: true, key: Shortcuts.key(.sendMessage)) { s in s.perform(["adopt", pane.paneRef, "--in-place"], host: host) })
                }
                c.append(PaletteCommand(s, id: "attach-pane-\(host):\(pane.paneRef)", group: "Other Terminals", title: "Attach — \(pane.title)", subtitle: label, keywords: pane.last_line ?? "", searchOnly: true, key: Shortcuts.key(.rowPrimary)) { s in ShellState.shared.activate(RowID.pane(host: host, ref: pane.paneRef).key, s, focusTerminal: true) })
            }
            for e in s.frames[host]?.history ?? [] where e.isResumable {
                guard let id = e.id else { continue }
                c.append(PaletteCommand(s, id: "history-\(host):\(id)", group: "History", title: "Resume \(e.name ?? id)", subtitle: label, searchOnly: true, key: Shortcuts.key(.rowPrimary)) { s in
                    Task { let result = await s.action(["history", "resume", id], host: host); if result.succeeded { s.openTerminal(host, e.name ?? id) } }
                })
            }
        }
        for id in Shortcuts.scope(.viewer).map(\.id) + Shortcuts.chatCommands + [.chatMode, .focusComposer, .nextUnit, .previousUnit, .focusList, .focusTerminal, .toggleExplorer] where ShellActions.enabled(id, s) {
            let sc = Shortcuts.find(id)
            c.append(PaletteCommand(s, id: "action-" + id.rawValue, group: sc.scope == .chat ? "Conversation" : "Airship", title: sc.title,
                                    keywords: "chat conversation composer tool reply session chip navigation", searchOnly: true, key: sc.key) { s in ShellActions.perform(id, s) })
        }
        if s.terminal != nil {
            c.append(PaletteCommand(s, id: "reconnect", group: "Airship", title: "Reconnect terminal", key: Shortcuts.key(.reconnect), mark: .info) { s in s.reconnectTerminal() })
            c.append(PaletteCommand(s, id: "close-terminal", group: "Airship", title: "Close terminal", subtitle: "the session keeps running", key: Shortcuts.key(.close), mark: .info) { s in s.closeTerminal() })
        } else if !s.units.isEmpty {
            c.append(PaletteCommand(s, id: "show-terminal", group: "Airship", title: "Show terminal", keywords: "pane attach", searchOnly: true, key: Shortcuts.key(.toggleTerminal), mark: .info) { s in ShellActions.perform(.toggleTerminal, s) })
        }
        c.append(PaletteCommand(s, id: "refresh-status", group: "Airship", title: "Refresh status", keywords: "feed reload", searchOnly: true, key: Shortcuts.key(.reconnect), mark: .info) { s in s.refresh() })
        c.append(PaletteCommand(s, id: "settings", group: "Airship", title: "Settings", keywords: "preferences", key: Shortcuts.key(.settings), mark: .info) { s in ShellActions.perform(.settings, s) })
        for tab in SettingsView.panes {
            c.append(PaletteCommand(s, id: "settings-\(tab)", group: "Airship", title: "Settings: \(tab)", keywords: "preferences", searchOnly: true, mark: .info) { s in s.settingsTab = tab; s.settingsOpen = true })
        }
        c.append(PaletteCommand(s, id: "shortcuts", group: "Airship", title: "Keyboard shortcuts", keywords: "keys help reference", key: Shortcuts.key(.shortcuts), mark: .info) { s in s.sheet = .shortcuts })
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
        c.append(PaletteCommand(s, id: "filter", group: "Airship", title: "Filter list", keywords: "search find narrow", searchOnly: true, key: Shortcuts.key(.filter), mark: .info) { s in ShellActions.perform(.filter, s) })
        if let t = s.toast, t.undo != nil {
            c.append(PaletteCommand(s, id: "undo-action", group: "Airship", title: t.undoLabel, keywords: "undo permissions stop close", key: Shortcuts.key(.undoAction), mark: .info) { s in ShellActions.perform(.undoAction, s) })
        }
        c.append(PaletteCommand(s, id: "tour", group: "Airship", title: "Take the Tour", keywords: "demo walkthrough help", key: Shortcuts.key(.tour)) { s in GuidedTour.shared.start(s) })
        if s.evacuateOffer != nil {
            c.append(PaletteCommand(s, id: "snooze-evacuate", group: "Airship", title: "Snooze evacuate offer", subtitle: "30 minutes", keywords: "evacuate banner dismiss later", key: Shortcuts.key(.snoozeEvacuate), mark: .info) { s in ShellActions.perform(.snoozeEvacuate, s) })
        }
        return c
    }

    static func results(_ s: AirshipStore) -> [PaletteCommand] { s.paletteResults.snapshot(s).rows }

    fileprivate static func rank(_ all: [PaletteCommand], query: String) -> [PaletteCommand] {
        let tokens = query.split(separator: " ").map(String.init)
        let ranked = all.enumerated().compactMap { i, c -> (Int, Int, PaletteCommand)? in
            let scores = tokens.map { PaletteScoring.score($0, title: c.title, rest: (c.subtitle ?? "") + " " + c.keywords + " " + c.group) }
            guard !scores.contains(0) else { return nil }
            return (scores.reduce(0, +) + (c.id.hasPrefix("role-") ? 200 : 0), i, c)
        }.sorted { $0.0 == $1.0 ? $0.1 < $1.1 : $0.0 > $1.0 }.map(\.2)
        return PaletteLayout.grouped(ranked)
    }
    static func move(_ s: AirshipStore, _ delta: Int) {
        let count = results(s).count
        guard count > 0 else { return }
        let index = min(s.paletteIndex, count - 1)
        s.paletteIndex = (index + delta + count) % count
    }
    static func jump(_ s: AirshipStore, toEnd: Bool) {
        s.paletteIndex = toEnd ? max(0, results(s).count - 1) : 0
    }
    static func run(_ s: AirshipStore, keepOpen: Bool = false) {
        let rows = results(s); guard !rows.isEmpty else { return }
        activate(rows[min(s.paletteIndex, rows.count - 1)], in: s, keepOpen: keepOpen)
    }

    static func activate(_ command: PaletteCommand, in store: AirshipStore, keepOpen: Bool = false) {
        if !keepOpen { store.paletteOpen = false }
        command.run()
        store.paletteResults.record(command.id, store)
    }
}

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
        let listH = PaletteLayout.listHeight(content: PaletteLayout.contentHeight(rows), available: GuidedTour.shared.step == 2 ? PaletteLayout.headerH + PaletteLayout.rowH * 2 + PaletteLayout.listPad : availableHeight - 96 - 44 - 28 - 2)
        let compact = width < 420
        let selectedIndex = min(store.paletteIndex, rows.count - 1)
        return VStack(spacing: 0) {
            HStack(spacing: Space.x8) {
                GlyphView(glyph: .search, size: .md, color: P.text3)
                TextField("", text: $store.paletteQuery, prompt: Text("Search or type a command…").foregroundStyle(P.text3))
                    .textFieldStyle(.plain).textStyle(.search).foregroundStyle(P.text).focused($focused)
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
                                PaletteRow(cmd: cmd, selected: i == selectedIndex, compact: compact) { Palette.activate(cmd, in: store) }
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
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Command palette")
    }
}

struct PaletteRow: View {
    let cmd: PaletteCommand
    let selected: Bool
    var compact = false
    let run: @MainActor () -> Void
    @State private var hover = false

    var body: some View {
        Button(action: run) {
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
        }
        .buttonStyle(.plain)
        .onHover { hover = $0 }
        .help(KeyCap.help(cmd.title, cmd.key))
        .accessibilityLabel(cmd.title + (cmd.subtitle.map { ", \($0)" } ?? ""))
        .accessibilityAddTraits(selected ? .isSelected : [])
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
