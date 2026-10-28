import SwiftUI
import Observation
import AppKit

struct QueuedAnswer: Codable, Equatable {
    var id: String
    var host: String
    var text: String?
    var accept: Bool
    var argv: [String] { ["answer", id] + (accept ? ["--accept"] : ["--text", text ?? ""]) + ["--operator"] }
}

@Observable final class AnswerQueue {
    let url: URL?
    private(set) var items: [QueuedAnswer] = []
    init(url: URL?) {
        self.url = url
        if let url, let data = try? Data(contentsOf: url) { items = (try? JSONDecoder().decode([QueuedAnswer].self, from: data)) ?? [] }
    }
    @discardableResult func put(_ answer: QueuedAnswer) -> Bool {
        items.removeAll { $0.id == answer.id }; items.append(answer); return save()
    }
    func remove(_ id: String, matching answer: QueuedAnswer? = nil) {
        items.removeAll { $0.id == id && (answer == nil || $0 == answer) }; _ = save()
    }
    private func save() -> Bool {
        guard let url else { return true }
        do {
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try JSONEncoder().encode(items).write(to: url, options: .atomic)
            return true
        } catch { return false }
    }
}

enum AppSheet: Identifiable {
    case removeHost(String), permissions(String), permissionUndo(String, String), models(String, Unit), addHost, move(PendingMove), evacuate(String), details(String), checks([Check]), shortcuts, send(String, Unit), rename(String, Unit), adopt(String, OtherPane)
    var id: String { String(describing: self) }
}

struct Toast {
    var message: String
    var hint: String?
    var command: String?
    var error: Bool
    var retry: (() -> Void)?
    var retryLabel = "Confirm"
}

@MainActor @Observable final class AirshipStore {
    var inventory: [InventoryHost] = []
    var frames: [String: HostStatus] = [:]
    var lastSeen: [String: Date] = [:]
    var feedUp = false
    var healthTime = Date()
    private(set) var feedInterval = 5
    var onboarding: Int? = 1
    var cliVersion = ""
    var doctorChecks: [Check] = []
    var writtenFiles: [String] = []
    var framework = FrameworkDescribe()
    var frameworkList = FrameworkList()
    var pendingSession: SessionLaunch?
    var sessions: [String: SessionLaunch] = [:]
    var terminal: TermTarget?
    var terminalModes: [String: Bool] = [:]
    var chatVisible = true
    var chatPreviewExpanded = false
    var chatPreviewAnchor: String?
    var chat = ChatSession()
    var termEnded = false
    var termGeneration = 0
    var sheet: AppSheet?
    var settingsOpen = false
    var settingsTab = "General"
    var settingsModelHost: String?
    var settingsOverridesOpen = false
    var focusedDecision: String?
    var paletteOpen = false
    var paletteQuery = ""
    var paletteIndex = 0
    var paletteArmed: String?
    var toast: Toast?
    var drag: MoveSource?
    var dropChecks: [String: HostCheck] = [:]
    var evacuateOffer: String?
    var showNumbers = false
    /// ⇧⌘E: the Explorer between the list and the terminal (Explorer.swift). Remembered across launches.
    var explorerOpen: Bool
    var cli: any CLIRunner
    let mock: Bool
    let fixtures: URL?
    let sessionPreferences: UserDefaults
    let answers: AnswerQueue
    let notifier: Notifier
    private var feed: Feed?
    private var launchID = UUID()
    private var retrying: Set<String> = []
    private var moveDetailCache: [String: (Date, MoveShow)] = [:]
    private var rosterCache: [String: (Date, ModelsList, ModelsDefaults)] = [:]
    private var frameworkIdentity: [String: String] = [:]
    private var toastGeneration = 0

    init(env: [String: String] = ProcessInfo.processInfo.environment, runner: (any CLIRunner)? = nil, preferences: UserDefaults = .standard) {
        sessionPreferences = preferences
        mock = env["AIRSHIP_MOCK"] == "1"
        explorerOpen = env["AIRSHIP_EXPLORER"] == "1" || (!mock && UserDefaults.standard.bool(forKey: "explorerOpen"))
        fixtures = mock ? Fixtures.directory(env: env) : nil
        cli = runner ?? (mock ? MockCLI(fixtures: fixtures) : CLI(path: CLILocator.locate(env: env, override: UserDefaults.standard.string(forKey: CLILocator.overrideKey))))
        answers = AnswerQueue(url: mock || runner != nil ? nil : AirshipPaths.support.appendingPathComponent("queued-answers.json"))
        notifier = Notifier(url: mock || runner != nil ? nil : AirshipPaths.support.appendingPathComponent("notified.json"), enabled: !mock && runner == nil)
    }

    var hosts: [String] {
        let ordered = inventory.filter(\.isLocal) + inventory.filter { !$0.isLocal }
        return ordered.compactMap(\.id) + frames.keys.filter { id in !ordered.contains { $0.id == id } }.sorted()
    }
    func label(_ host: String) -> String { frames[host]?.label ?? inventory.first { $0.id == host }?.label ?? host }
    func permissions(_ host: String) -> HostPermissions? { frames[host]?.permissions ?? inventory.first { $0.id == host }?.permissions }
    func isStale(_ host: String, now: Date? = nil) -> Bool { !feedUp || frames[host]?.reachable == false || (now ?? healthTime).timeIntervalSince(lastSeen[host] ?? .distantPast) >= Double(feedInterval * 2) }
    var units: [(String, Unit)] { hosts.flatMap { h in (frames[h]?.units ?? []).map { (h, $0) } } }
    var decisions: [(String, Decision)] { hosts.flatMap { h in (frames[h]?.decisions ?? []).filter { $0.status == nil || $0.status == "open" || $0.isMoving }.map { (h, $0) } }.sorted { ($0.1.created ?? 0) < ($1.1.created ?? 0) } }
    var unattendedCount: Int { hosts.filter { permissions($0)?.mode == "unattended" }.count }
    /// Every host has reported and none runs a unit: the list shows one empty state instead of per-host "No units" (§6.7).
    var allHostsEmpty: Bool { !hosts.isEmpty && units.isEmpty && hosts.allSatisfy { frames[$0] != nil } }

    func launch() async {
        let id = UUID(); launchID = id
        feed?.stop()
        feedUp = false
        rosterCache.removeAll()
        if let requested = ProcessInfo.processInfo.environment["AIRSHIP_FIRSTRUN"].flatMap(Int.init), (1...4).contains(requested) { onboarding = requested; return }
        guard cli.path != nil else { onboarding = 1; return }
        let version = await cli.run(["version"])
        guard launchID == id else { return }
        guard version.succeeded else { show(version, args: ["version"]); onboarding = 2; return }
        let v = version.data(as: VersionInfo.self)
        cliVersion = v?.version ?? "unknown"
        guard v?.schema == Schema.id, Schema.version(cliVersion, atLeast: Schema.minCLI) else { onboarding = 2; return }
        let doctor = await cli.run(["doctor"])
        guard launchID == id else { return }
        doctorChecks = doctor.data(as: CheckReport.self)?.checks ?? []
        if doctorChecks.contains(where: { $0.grade == "fail" && ["tmux.missing", "tmux.version"].contains($0.id ?? "") }) { onboarding = 3; return }
        if doctorChecks.contains(where: { $0.grade == "fail" && $0.id == "init.missing" }) { onboarding = 4; return }
        if !doctor.succeeded { show(doctor, args: ["doctor"]) }
        onboarding = nil
        await reloadInventory()
        guard launchID == id else { return }
        await reloadFramework()
        guard launchID == id else { return }
        let f = Feed(path: mock ? nil : cli.path, fixtures: fixtures, onLine: { [weak self] line in
            guard let self, self.launchID == id else { return }; self.apply(line)
        }, onState: { [weak self] up in
            guard let self, self.launchID == id else { return }; self.feedUp = up
        }, onInterval: { [weak self] interval in
            guard let self, self.launchID == id else { return }; self.feedInterval = interval
        })
        feed = f
        f.start(interval: 5)
    }

    func reloadInventory() async {
        let e = await cli.run(["host", "ls"])
        if e.succeeded, let hosts = e.data(as: HostList.self)?.hosts {
            let removed = Set(inventory.compactMap(\.id)).subtracting(hosts.compactMap(\.id))
            for id in removed { frames.removeValue(forKey: id); lastSeen.removeValue(forKey: id) }
            let changed = Set(inventory.compactMap(\.id)) != Set(hosts.compactMap(\.id))
            inventory = hosts
            if changed { feed?.restart() }
            for id in hosts.compactMap(\.id) where lastSeen[id] == nil { lastSeen[id] = Date() }
        } else if !e.succeeded { show(e, args: ["host", "ls"]) }
    }
    func reloadFramework() async {
        let e = await cli.run(["framework", "describe"])
        if e.succeeded { framework = e.data(as: FrameworkDescribe.self) ?? FrameworkDescribe() } else { show(e, args: ["framework", "describe"]) }
    }
    func roster(_ host: String, fresh: Bool = false) async -> (ModelsList, ModelsDefaults) {
        if !fresh, let (at, models, defaults) = rosterCache[host], Date().timeIntervalSince(at) < 60 { return (models, defaults) }
        let models = await cli.run(["models", "ls", "--all"], host: host)
        let defaults = await cli.run(["models", "defaults"], host: host)
        if !models.succeeded { show(models, args: ["models", "ls"], host: host) }
        if !defaults.succeeded { show(defaults, args: ["models", "defaults"], host: host) }
        let pair = (models.data(as: ModelsList.self) ?? ModelsList(), defaults.data(as: ModelsDefaults.self) ?? ModelsDefaults())
        rosterCache[host] = (Date(), pair.0, pair.1)
        return pair
    }
    func moveDetail(_ id: String) async -> MoveShow {
        if let (date, detail) = moveDetailCache[id], Date().timeIntervalSince(date) < 5 { return detail }
        let args = ["move", "show", id]
        let e = await cli.run(args)
        if !e.succeeded { show(e, args: args) }
        let detail = e.data(as: MoveShow.self) ?? MoveShow()
        moveDetailCache[id] = (Date(), detail)
        return detail
    }
    func apply(_ line: FeedLine) {
        switch line {
        case .host(let id, let status, _):
            var visible = status
            if ProcessInfo.processInfo.environment["AIRSHIP_FIRSTRUN"] == "5" { visible.units = []; visible.decisions = []; visible.moves = []; visible.other = []; visible.history = []; visible.capacity?.used = 0; visible.capacity?.heavy_used = 0 }
            for unit in visible.units ?? [] {
                if unit.activity == "working" || unit.last_message?.isEmpty == false { sessions[id + "|" + unit.displayName]?.markSubmitted() }
            }
            frames[id] = visible; lastSeen[id] = Date()
            notifier.consume(host: id, frame: status, focus: { [weak self] unit in self?.focus(host: id, unit: unit) }, decisionFocus: { [weak self] in self?.revealDecision($0) })
            if let identity = status.framework?.identity, identity != frameworkIdentity[id] {
                frameworkIdentity[id] = identity
                Task { await reloadFramework() }
            }
            Task { await retryAnswers() }
        case .beat(let id, _):
            lastSeen[id] = Date()
            if frames[id]?.reachable == false { frames[id]?.reachable = true; frames[id]?.error = nil }
            Task { await retryAnswers() }
        case .hostError(let id, let error, _):
            if frames[id] == nil { frames[id] = HostStatus(id: id) }
            frames[id]?.reachable = false; frames[id]?.error = error
            if lastSeen[id] == nil { lastSeen[id] = Date() }
        case .final(let e): if !e.succeeded { show(e, args: ["status"]) }
        case .invalid: break
        }
        updateHealth()
        PowerWatch.updateAssertion(store: self)
    }

    func updateHealth(now: Date = Date()) {
        healthTime = now
        let blockedOthers = hosts.reduce(0) { $0 + (frames[$1]?.other ?? []).filter { $0.runtime != nil && $0.blocked != nil }.count }
        let n = decisions.filter { $0.1.status == "open" }.count + units.filter { $0.1.blocked != nil }.count + blockedOthers
        if !mock { NSApp.dockTile.badgeLabel = n > 0 ? String(n) : hosts.contains(where: { isStale($0) }) ? "!" : nil }
        for host in hosts { notifier.unreachable(host, duration: isStale(host) ? now.timeIntervalSince(lastSeen[host] ?? now) : 0) }
    }

    /// Runs a command, refreshes the feed and reports the result. A bare success ("Done", no message) stays quiet
    /// while a sheet is open or when the caller asks for `silent` (§3.12: nothing toasts behind a sheet).
    @discardableResult func action(_ args: [String], host: String? = nil, silent: Bool = false) async -> Envelope {
        let e = await cli.run(args, host: host)
        feed?.refresh()
        if !(e.succeeded && (silent || sheet != nil) && message(of: e).isEmpty) { show(e, args: args, host: host) }
        if e.succeeded {
            if args.first == "host" { await reloadInventory() }
            if args.first == "framework" { await reloadFramework() }
            if ["config", "models"].contains(args.first ?? "") { rosterCache.removeAll() }
        }
        return e
    }
    func perform(_ args: [String], host: String? = nil) { Task { await action(args, host: host) } }
    /// The line a toast would show for an envelope: its error, its `message`, or its warnings; empty for a bare success.
    func message(of e: Envelope) -> String {
        e.error?.message ?? e.data?["message"]?.string ?? (e.warnings ?? []).compactMap(\.message).joined(separator: " · ")
    }
    func show(_ e: Envelope, args: [String], host: String? = nil) {
        let hint = e.error?.hint
        let command = "airship " + Shell.join(CLIArgs.full(args, host: host))
        let msg = message(of: e)
        setToast(Toast(message: !msg.isEmpty ? msg : e.succeeded ? "Done" : "Command failed", hint: hint, command: e.succeeded ? nil : command, error: !e.succeeded))
    }
    func setToast(_ value: Toast, duration: TimeInterval = 6) {
        toast = value; toastGeneration += 1
        let generation = toastGeneration
        if !value.error { Task { try? await Task.sleep(nanoseconds: UInt64(duration * 1_000_000_000)); if generation == toastGeneration { toast = nil } } }
    }
    func openTerminal(_ host: String, _ target: String, title: String? = nil) {
        let id = host + "|" + target
        if terminal?.id != id { chat.close(); chat.draft = "" }
        if terminalModes[id] == nil {
            let unit = units.first { $0.0 == host && $0.1.displayName == target }?.1
            let shell = frames[host]?.other?.contains { $0.paneRef == target } == true
            if shell || (unit != nil && unit?.runtime?.isEmpty != false) { terminalModes[id] = true }
        }
        pendingSession = nil
        terminal = TermTarget(host: host, target: target, title: title ?? target); termEnded = false
    }
    func closeTerminal() { chat.close(); pendingSession = nil; terminal = nil; termEnded = false }
    func toggleExplorer() { explorerOpen.toggle(); if !mock { UserDefaults.standard.set(explorerOpen, forKey: "explorerOpen") } }
    /// The open unit's folder when it runs on this Mac; the Explorer marks it.
    var terminalFolder: String? {
        guard let t = terminal, inventory.first(where: { $0.id == t.host })?.isLocal == true else { return nil }
        return units.first { $0.0 == t.host && $0.1.displayName == t.target }?.1.dir
    }
    func newAgent(in dir: String) {
        beginNew("agent", host: inventory.first(where: \.isLocal)?.id ?? "local", folder: dir)
    }
    /// Files dropped on (or inserted into) the open terminal: their paths are typed in, Terminal-style. A unit
    /// on another host can't read this Mac's disk, so `airship upload` copies them there first (app.md §11.3).
    func dropFiles(_ urls: [URL]) {
        guard let t = terminal, !urls.isEmpty else { return }
        let paste = { (paths: [String]) in
            NotificationCenter.default.post(name: .airshipPasteTerminal, object: DropPaths.typed(paths))
            NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
        }
        if inventory.first(where: { $0.id == t.host })?.isLocal == true { paste(urls.map(\.path)); return }
        let what = urls.count == 1 ? urls[0].lastPathComponent : "\(urls.count) files"
        setToast(Toast(message: "Uploading \(what) to \(label(t.host))…", error: false))
        Task {
            let args = ["upload"] + urls.map(\.path)
            let e = await cli.run(args, host: t.host, timeout: 660)   // the CLI allows 120 s + 1 s per MiB, up to 512 MiB
            guard e.succeeded else { show(e, args: args, host: t.host); return }
            let paths = (e.data?["paths"]?.array ?? []).compactMap(\.string)
            guard paths.count == urls.count else { setToast(Toast(message: "Upload returned no paths", error: true)); return }
            toast = nil
            if terminal == t { paste(paths) } else { setToast(Toast(message: "Uploaded to \(label(t.host)); that terminal is no longer open", error: false)) }
        }
    }
    func reconnectTerminal() { termGeneration += 1; termEnded = false }
    func revealDecision(_ id: String) { focusedDecision = id; if !mock { NSApp.activate(ignoringOtherApps: true) } }
    func focus(host: String, unit: String?) { if let unit { openTerminal(host, unit) }; NSApp.activate(ignoringOtherApps: true) }
    func send(host: String, unit: String, text: String, queue: Bool = false) async {
        let args = ["send", unit, "--text", text] + (queue ? ["--queue"] : [])
        let e = await action(args, host: host)
        if e.code == "not_ready" { toast?.retryLabel = "Send when ready"; toast?.retry = { [weak self] in Task { await self?.send(host: host, unit: unit, text: text, queue: true) } } }
    }
    func chooseDialog(host: String, target: String, blocked: Blocked, choice: Int, adoptFirst: Bool = false) async {
        guard let fingerprint = blocked.fingerprint, !blocked.terminalOnly else { return }
        var managedTarget = target
        if adoptFirst {
            let e = await action(["adopt", target, "--in-place"], host: host)
            guard e.succeeded else { return }
            managedTarget = e.data?["unit"]?["name"]?.string ?? e.data?["unit"]?["id"]?.string ?? target
        }
        let e = await action(["dialog", managedTarget, "--choose", String(choice), "--fingerprint", fingerprint, "--operator"], host: host)
        if e.code == "dialog_changed" { refresh() }
    }
    func answer(_ decision: Decision, host: String, text: String? = nil, accept: Bool = false) async {
        guard let id = decision.id else { return }
        let item = QueuedAnswer(id: id, host: host, text: text, accept: accept)
        if decision.isMoving {
            queueAnswer(item); return
        }
        let e = await action(item.argv, host: host)
        if e.code == "decision_moving" { queueAnswer(item) }
        else if e.succeeded { answers.remove(id, matching: item) }
    }
    private func queueAnswer(_ item: QueuedAnswer) {
        let saved = answers.put(item)
        setToast(Toast(message: saved ? "Queued; sent after the move" : "Answer queued in memory; could not save it for after a quit", hint: saved ? nil : "Keep the app open and check Application Support/Airship permissions.", error: !saved))
    }
    func retryAnswers() async {
        for item in answers.items where !retrying.contains(item.id) {
            guard answers.items.contains(item), let (host, _) = decisions.first(where: { $0.1.id == item.id && !$0.1.isMoving }) else { continue }
            retrying.insert(item.id)
            let e = await action(item.argv, host: host)
            if e.succeeded { answers.remove(item.id, matching: item) }
            retrying.remove(item.id)
        }
    }
    func beginDrag(_ source: MoveSource) {
        drag = source; dropChecks = [:]
        Task {
            let e = await cli.run(["move", "check", source.target, "--to", "all"])
            guard drag == source else { return }
            if e.succeeded {
                let report = e.data(as: MoveCheckAll.self)
                dropChecks = (report?.hosts ?? [:]).mapValues { host in
                    var host = host
                    host.checks = (report?.source?.checks ?? []) + (host.checks ?? [])
                    if host.checks?.contains(where: { $0.grade == "fail" }) == true { host.verdict = "fail" }
                    return host
                }
            } else { show(e, args: ["move", "check", source.target, "--to", "all"]) }
        }
    }
    func drop(_ source: MoveSource, to host: String) {
        guard source.host != host else { return }
        if drag == source, let check = dropChecks[host], check.verdict == "fail", !(check.checks ?? []).allSatisfy({ $0.grade != "fail" || $0.leavable == true }) {
            setToast(Toast(message: check.headline ?? "Destination failed preflight", error: true)); return
        }
        sheet = .move(PendingMove(source: source, to: host)); drag = nil; dropChecks = [:]
    }
    @discardableResult func detach(_ args: [String], host: String?) -> Envelope {
        let log = AirshipPaths.jobs + "/adopt-\(UUID().uuidString).log"
        let e = cli.spawnDetached(args, host: host, log: log)
        show(e, args: args, host: host); feed?.refresh()
        return e
    }
    func wake() { feed?.restart(); perform(["tick"]) }
    func visibility(_ visible: Bool, locked: Bool = false) {
        chatVisible = visible && !locked
        if !chatVisible { chat.close() }
        let desired = IntervalPolicy.desired(visible: visible, locked: locked)
        if let feed { feed.setInterval(desired) } else { feedInterval = desired }
    }
    func refresh() { feed?.refresh() }
    func shutdown() { chat.close(); launchID = UUID(); feed?.stop(); notifier.flush(); PowerWatch.releaseAssertion() }
}
