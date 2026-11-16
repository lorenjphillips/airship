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
    case removeHost(String), permissions(String), permissionUndo(String, String), models(String, Unit), addHost, hostHealth(String), move(PendingMove), evacuate(String), details(String), checks([Check]), shortcuts, historySearch, savedDrafts, send(String, Unit), rename(String, Unit), adopt(String, OtherPane)
    var id: String { String(describing: self) }
}

struct Toast {
    var message: String
    var hint: String?
    var command: String?
    var error: Bool
    var retry: (() -> Void)?
    var retryLabel = "Confirm"
    var undo: (() -> Void)?
    var undoLabel = "Undo"
    var undoTakesFocus = false
    var connectionHost: String?
}

enum ConnectionPhase: String {
    case starting, connecting, connected, reconnecting, offline, failed
    var title: String {
        switch self {
        case .starting: "Starting Airship…"
        case .connecting: "Connecting…"
        case .connected: "Connected"
        case .reconnecting: "Reconnecting…"
        case .offline: "Connection unavailable"
        case .failed: "Connection failed"
        }
    }
}

@MainActor @Observable final class AirshipStore {
    var inventory: [InventoryHost] = [] { didSet { rebuildRows() } }
    @ObservationIgnored private let frameTable = HostFrames()
    var frames: HostFrames {
        get { frameTable }
        set { frameTable.replace(with: newValue) }
    }
    private(set) var units: [(String, Unit)] = []
    private(set) var decisions: [(String, Decision)] = []
    private(set) var historyCount = 0
    private var unitKeys: Set<String> = []
    @ObservationIgnored private var unitRows: [String: UnitRow] = [:]
    func unit(_ host: String, _ name: String) -> Unit? {
        _ = unitKeys
        return unitRows[host + "|" + name]?.unit
    }
    @ObservationIgnored private let snapshots: SnapshotCache
    @ObservationIgnored private var historyUnits: [String: Set<String>] = [:]
    private var supportingLoaded = false
    private var supportingLoading = false
    private var inventoryLive = false
    private var ensuredService = false
    @ObservationIgnored var lastSeen: [String: Date] = [:] { didSet { refreshStale() } }
    private var frameTimes: [String: Double] = [:]
    var feedUp = false { didSet { refreshStale() } }
    private(set) var active = true
    @ObservationIgnored var healthTime = Date() { didSet { refreshStale() } }
    private(set) var feedInterval = 5 { didSet { refreshStale() } }
    private(set) var staleHosts: Set<String> = []
    var onboarding: Int?
    var connection: ConnectionPhase = .starting
    var connectionFailure: Envelope?
    var connectionCommand: [String] = ["service", "status"]
    var localHost: String?
    private var recovering = false
    private var feedFailures = 0
    private let feedsEnabled: Bool
    var cliVersion = ""
    var doctorChecks: [Check] = []
    var writtenFiles: [String] = []
    var framework = FrameworkDescribe()
    var frameworkList = FrameworkList()
    var launchQueued = false
    var pendingSession: SessionLaunch?
    var sessions: [String: SessionLaunch] = [:]
    var ownedSessions: [String: SessionLaunch] = [:]
    var terminal: TermTarget? {
        willSet { if terminal?.id != newValue?.id { invalidateTerminalAttachment() } }
        didSet { if oldValue?.id != terminal?.id { fileDropSurface = UUID() } }
    }
    var terminalModes: [String: Bool] = [:] {
        didSet {
            if let target = terminal, (oldValue[target.id] == true) != (terminalModes[target.id] == true) { fileDropSurface = UUID(); invalidateTerminalAttachment() }
            // Stop the follower before SwiftUI schedules the replacement workspace task.
            if let target = terminal, terminalModes[target.id] == true,
               oldValue[target.id] != true { chat.close() }
        }
    }
    // ASSUMED(Take over lasts only for this app process and this unit session identity.)
    var takenOver: Set<String> = []
    private var selectedUnit: (String, Unit)?
    private var retainedUnits: [String: Unit] = [:]
    func unitForDisplay(_ target: TermTarget) -> Unit? {
        let cached = selectedUnit?.0 == target.id ? selectedUnit?.1 : retainedUnits[target.id]
        let current = unit(target.host, target.target)
        if let saved = cached?.unit_id, let currentID = current?.unit_id, saved != currentID { return cached }
        return current ?? cached
    }
    func takeoverKey(_ target: TermTarget) -> String {
        let unit = unitForDisplay(target)
        return target.id + "|" + (unit?.takeoverIdentity ?? "unknown")
    }
    func canCompose(_ target: TermTarget) -> Bool {
        guard let unit = unitForDisplay(target) else { return historyHit == nil && sessions[target.id]?.submitted == false }
        return unit.allowsComposition(takenOver: takenOver.contains(takeoverKey(target)))
    }
    func canSend(_ target: TermTarget) -> Bool {
        guard canMutate(target.host), let current = unit(target.host, target.target) else { return false }
        return current.unit_id == unitForDisplay(target)?.unit_id
    }
    var chatVisible = true { didSet { if oldValue != chatVisible { fileDropSurface = UUID(); invalidateTerminalAttachment() } } }
    let historySearch = HistorySearch()
    var historyHit: HistoryHit? { didSet { if oldValue?.id != historyHit?.id { fileDropSurface = UUID(); laneDetails.invalidate() } } }
    var findPreview: String?
    var chatPreviewExpanded = false
    var commandPreview: String?
    var chatPreviewAnchor: String?
    var chat: ChatSession
    var termEnded = false
    var termGeneration = 0
    let terminalReader = TerminalAttachmentReader()
    let laneDetails = LaneDetailReader()
    func terminalAttachment(_ target: TermTarget) -> TerminalAttachment {
        TerminalAttachment(target: target, unit: unitForDisplay(target), generation: termGeneration)
    }
    func ownsTerminalAttachment(_ attachment: TerminalAttachment) -> Bool {
        active && chatVisible && terminal?.id == attachment.target.id && terminalAttachment(attachment.target) == attachment
    }
    func invalidateTerminalAttachment() { terminalReader.cancel(); laneDetails.invalidate(); termGeneration += 1 }
    var sheet: AppSheet?
    var settingsOpen = false
    var settingsTab = "General"
    var settingsModelHost: String?
    var settingsOverridesOpen = false
    var focusedDecision: String?
    var paletteOpen = false
    var paletteQuery = ""
    var paletteIndex = 0
    var toast: Toast?
    var drag: MoveSource? { willSet { if drag != newValue { dragRead?.cancel(); dragRead = nil } } }
    private var dragRead: Task<Void, Never>?
    var dropChecks: [String: HostCheck] = [:]
    var evacuateOffer: String?
    var showNumbers = false
    /// ⇧⌘E: the trailing Explorer inspector (Explorer.swift). Remembered across launches.
    var fileTransfers: [String: FileTransfer] = [:]
    var fileDropSurface = UUID()
    var queuedFileDrops: [String: [PendingFileDrop]] = [:]
    var fileDropHover: String?
    var explorerOpen: Bool
    var cli: any CLIRunner
    var machineApprovals: Set<String> = []
    private var answeringDialogs: Set<String> = []
    private var clearedDialogs: [String: String] = [:]
    var machineApprovalFailures: [String: Envelope] = [:]
    var runtimeSignIns: [String: RuntimeSignInModel] = [:]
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
    private var readGenerations: [String: UUID] = [:]
    private var frameworkIdentity: [String: String] = [:]
    private var toastGeneration = 0

    init(env: [String: String] = ProcessInfo.processInfo.environment, runner: (any CLIRunner)? = nil, preferences: UserDefaults = .standard, feedsEnabled: Bool? = nil, snapshotDirectory: URL? = nil) {
        sessionPreferences = preferences
        self.feedsEnabled = feedsEnabled ?? (runner == nil)
        chat = ChatSession(draftPreferences: preferences, durableDrafts: runner == nil)
        mock = env["AIRSHIP_MOCK"] == "1"
        explorerOpen = env["AIRSHIP_EXPLORER"] == "1" || (!mock && UserDefaults.standard.bool(forKey: "explorerOpen"))
        fixtures = mock ? Fixtures.directory(env: env) : nil
        cli = runner ?? (mock ? MockCLI(fixtures: fixtures) : CLI(path: CLILocator.locate(env: env, override: UserDefaults.standard.string(forKey: CLILocator.overrideKey))))
        answers = AnswerQueue(url: mock || runner != nil ? nil : AirshipPaths.support.appendingPathComponent("queued-answers.json"))
        notifier = Notifier(url: mock || runner != nil ? nil : AirshipPaths.support.appendingPathComponent("notified.json"), enabled: !mock && runner == nil)
        snapshots = SnapshotCache(directory: mock ? nil : snapshotDirectory ?? (runner != nil ? nil : AirshipPaths.support.appendingPathComponent("Snapshots", isDirectory: true)))
        frameTable.onChange = { [weak self] _ in self?.refreshStale(); self?.rebuildRows() }
        restoreSnapshot()
    }

    private func restoreSnapshot() {
        let cached = snapshots.load()
        guard !cached.inventory.isEmpty else { return }
        inventory = cached.inventory
        localHost = cached.inventory.first(where: \.isLocal)?.id
        for (host, saved) in cached.hosts {
            lastSeen[host] = Date(timeIntervalSince1970: saved.saved)
            frameTable[host] = saved.status
        }
    }

    private func rebuildRows() {
        let order = hosts
        let nextUnits = order.flatMap { h in (frameTable[h]?.units ?? []).map { (h, $0) } }
        if !nextUnits.elementsEqual(units, by: { $0.0 == $1.0 && $0.1 == $1.1 }) { units = nextUnits }
        var keys = Set<String>()
        for (host, unit) in nextUnits {
            let key = host + "|" + unit.displayName
            guard keys.insert(key).inserted else { continue }
            if let row = unitRows[key] { if row.unit != unit { row.unit = unit } } else { unitRows[key] = UnitRow(unit) }
        }
        if keys != unitKeys {
            for key in unitKeys.subtracting(keys) { unitRows.removeValue(forKey: key) }
            unitKeys = keys
        }
        let history = order.reduce(0) { $0 + (frameTable[$1]?.history?.count ?? 0) }
        if history != historyCount { historyCount = history }
        let nextDecisions = order.flatMap { h in (frameTable[h]?.decisions ?? []).filter { $0.status == nil || $0.status == "open" || $0.isMoving || $0.isDeliveryUnknown }.map { (h, $0) } }.sorted { ($0.1.created ?? 0) < ($1.1.created ?? 0) }
        if !nextDecisions.elementsEqual(decisions, by: { $0.0 == $1.0 && $0.1 == $1.1 }) { decisions = nextDecisions }
    }

    var hosts: [String] {
        let ordered = inventory.filter(\.isLocal) + inventory.filter { !$0.isLocal }
        return ordered.compactMap(\.id) + frames.keys.filter { id in !ordered.contains { $0.id == id } }.sorted()
    }
    func label(_ host: String) -> String { frames[host]?.label ?? inventory.first { $0.id == host }?.label ?? host }
    func permissions(_ host: String) -> HostPermissions? { frames[host]?.permissions ?? inventory.first { $0.id == host }?.permissions }
    func isStale(_ host: String, now: Date? = nil) -> Bool {
        guard let now else { return frames[host] == nil || staleHosts.contains(host) }
        return stale(host, now: now)
    }
    private func stale(_ host: String, now: Date) -> Bool { !feedUp || frames[host] == nil || frames[host]?.reachable == false || frames[host]?.error != nil || now.timeIntervalSince(lastSeen[host] ?? .distantPast) >= Double(feedInterval * 2) }
    private func refreshStale() {
        let next = Set(frames.keys.filter { stale($0, now: healthTime) })
        if next != staleHosts { staleHosts = next }
    }
    var unattendedCount: Int { hosts.filter { permissions($0)?.mode == "unattended" }.count }
    /// Every host has reported and none runs a unit: the list shows one empty state instead of per-host "No units" (§6.7).
    var allHostsEmpty: Bool { !hosts.isEmpty && units.isEmpty && hosts.allSatisfy { frames[$0] != nil } }

    func launch() async {
        active = true
        let id = UUID(); launchID = id
        feed?.stop()
        feed = nil
        feedUp = false
        connection = frames.isEmpty ? .starting : .reconnecting
        connectionFailure = nil
        onboarding = nil
        feedFailures = 0
        supportingLoaded = false; supportingLoading = false; inventoryLive = false; ensuredService = false
        rosterCache.removeAll()
        readGenerations.removeAll()
        if let requested = ProcessInfo.processInfo.environment["AIRSHIP_FIRSTRUN"].flatMap(Int.init), (1...4).contains(requested) { onboarding = requested; return }
        guard cli.path != nil else { onboarding = 1; return }
        connection = frames.isEmpty ? .connecting : .reconnecting
        startFeed(id)
        await loadSupporting(id)
    }

    private func loadSupporting(_ id: UUID) async {
        supportingLoading = true
        defer { if launchID == id { supportingLoading = false } }
        async let versionRead = cli.run(["version"])
        async let doctorRead = cli.run(["doctor"])
        async let inventoryRead = reloadInventory(report: false)
        async let frameworkRead = reloadFramework(report: false)
        let (version, doctor, inventory, framework) = await (versionRead, doctorRead, inventoryRead, frameworkRead)
        guard launchID == id, !Task.isCancelled else { return }
        guard version.succeeded else { stopFeed(); failConnection(version, args: ["version"]); return }
        let v = version.data(as: VersionInfo.self)
        cliVersion = v?.version ?? "unknown"
        guard v?.schema == Schema.id, Schema.version(cliVersion, atLeast: Schema.minCLI) else { stopFeed(); onboarding = 2; return }
        if !mock, inventory.code == "service_unavailable" {
            if AppIdentity.isDevelopment || ensuredService { failConnection(inventory, args: ["service", "status"]); return }
            ensuredService = true
            connection = .starting
            let ready = await cli.run(["service", "ensure", "--operator"])
            guard launchID == id, !Task.isCancelled else { return }
            guard ready.succeeded else {
                if ready.error?.details?["reason"]?.string == "not_registered" { onboarding = 4 }
                failConnection(ready, args: ["service", "ensure", "--operator"])
                return
            }
            connection = frames.isEmpty ? .connecting : .reconnecting
            feed?.restart()
            await loadSupporting(id)
            return
        }
        doctorChecks = doctor.data(as: CheckReport.self)?.checks ?? []
        if doctorChecks.contains(where: { $0.grade == "fail" && ["tmux.missing", "tmux.version"].contains($0.id ?? "") }) { onboarding = 3; return }
        if doctorChecks.contains(where: { $0.grade == "fail" && $0.id == "init.missing" }) { onboarding = 4; return }
        onboarding = nil
        supportingLoaded = inventory.succeeded && framework.succeeded
        if supportingLoaded, feedUp { connectionFailure = nil }
        if let failed = [("doctor", doctor), ("host ls", inventory), ("framework describe", framework)].first(where: { !$0.1.succeeded }) {
            show(failed.1, args: failed.0.split(separator: " ").map(String.init))
        }
    }

    private func stopFeed() { feed?.stop(); feed = nil; feedUp = false }

    private func startFeed(_ id: UUID) {
        guard feedsEnabled else { return }
        let f = Feed(path: mock ? nil : cli.path, fixtures: fixtures, onLine: { [weak self] line in
            guard let self, self.launchID == id else { return }; self.apply(line)
        }, onState: { [weak self] up in
            guard let self, self.launchID == id else { return }; self.feedState(up)
        }, onInterval: { [weak self] interval in
            guard let self, self.launchID == id else { return }; self.feedInterval = interval
        })
        feed = f
        f.start(interval: 5)
    }

    func preparePreviewFeed() -> Bool {
        guard mock, ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW"] == "1", let fixtures,
              let text = try? String(contentsOf: fixtures.appendingPathComponent("status.jsonl"), encoding: .utf8) else { return false }
        feed?.stop(); feed = nil; launchID = UUID(); frameTimes = [:]
        for raw in text.split(separator: "\n") {
            guard let value = try? JSONDecoder().decode(JSONValue.self, from: Data(raw.utf8)),
                  let data = try? JSONEncoder().encode(Fixtures.relativize(value)) else { return false }
            let line = FeedParser.parse(data)
            if case .invalid = line { return false }
            apply(line)
        }
        return !frames.isEmpty
    }

    func feedState(_ up: Bool) {
        let recovered = up && !feedUp
        feedUp = up
        if up {
            feedFailures = 0; connection = .connected
            if recovered, !supportingLoaded, !supportingLoading, feed != nil, onboarding == nil, connectionFailure == nil || CLIArgs.connectionFailure(connectionFailure ?? .success()) {
                let id = launchID
                Task { if launchID == id { await loadSupporting(id) } }
            }
        } else {
            laneDetails.invalidate()
            frameTimes.removeAll()
            feedFailures += 1
            if let connectionFailure, !CLIArgs.connectionFailure(connectionFailure) || connectionFailure.error?.details?["retryable"]?.bool == false { connection = .failed }
            else { connection = feedFailures >= 4 ? .offline : frames.isEmpty ? .connecting : .reconnecting }
        }
    }

    private func failConnection(_ result: Envelope, args: [String]) {
        laneDetails.invalidate()
        connectionFailure = result; connectionCommand = args
        connection = CLIArgs.connectionFailure(result) && result.error?.details?["retryable"]?.bool != false ? .offline : .failed
    }

    var localConnectionHost: String { localHost ?? inventory.first(where: \.isLocal)?.id ?? "local" }

    func recoverConnection(_ host: String? = nil) {
        guard !recovering else { return }
        recovering = true
        let id = launchID
        Task {
            defer { recovering = false }
            guard launchID == id else { return }
            if let host, host != localConnectionHost {
                let result = await cli.run(["status"], host: host)
                guard launchID == id else { return }
                if result.succeeded, let snapshot = result.data(as: StatusData.self) {
                    for status in snapshot.hosts ?? [] where status.id == host { apply(.host(id: host, status: status, ts: snapshot.ts)) }
                } else if !result.succeeded { show(result, args: ["status"], host: host) }
                refresh()
            } else { await launch() }
        }
    }

    func connectionRecovered(_ host: String) {
        guard frames[host]?.reachable != false, frames[host]?.error == nil else { return }
        if toast?.connectionHost == host { toast = nil; toastGeneration += 1 }
        if host == localConnectionHost { connectionFailure = nil }
    }

    func canMutate(_ host: String) -> Bool {
        guard active else { return false }
        let host = host == "local" ? localConnectionHost : host
        if mock || !feedsEnabled { return frames[host]?.reachable != false }
        return connection == .connected && !isStale(host)
    }

    @discardableResult func reloadInventory(report: Bool = true) async -> Envelope {
        let id = launchID
        let reading = UUID(); readGenerations["inventory"] = reading
        let e = await cli.run(["host", "ls"])
        guard launchID == id, readGenerations["inventory"] == reading, !Task.isCancelled else { return e }
        if e.succeeded, let hosts = e.data(as: HostList.self)?.hosts {
            let removed = Set(inventory.compactMap(\.id)).subtracting(hosts.compactMap(\.id))
            for id in removed { frames.removeValue(forKey: id); lastSeen.removeValue(forKey: id); historyUnits.removeValue(forKey: id); snapshots.remove(host: id) }
            let changed = inventoryLive && Set(inventory.compactMap(\.id)) != Set(hosts.compactMap(\.id))
            if inventory != hosts { inventory = hosts; snapshots.save(inventory: hosts) }
            inventoryLive = true
            localHost = hosts.first(where: \.isLocal)?.id ?? localHost
            if changed { feed?.restart() }
            for id in hosts.compactMap(\.id) where lastSeen[id] == nil { lastSeen[id] = Date() }
        } else if !e.succeeded, report { show(e, args: ["host", "ls"]) }
        return e
    }
    @discardableResult func reloadFramework(report: Bool = true) async -> Envelope {
        let id = launchID
        let reading = UUID(); readGenerations["framework"] = reading
        let e = await cli.run(["framework", "describe"])
        guard launchID == id, readGenerations["framework"] == reading, !Task.isCancelled else { return e }
        if e.succeeded { framework = e.data(as: FrameworkDescribe.self) ?? FrameworkDescribe() } else if report { show(e, args: ["framework", "describe"]) }
        return e
    }
    private func reloadHistory(_ host: String) {
        guard feedsEnabled, !mock else { return }
        let id = launchID
        let reading = UUID(); readGenerations["history|" + host] = reading
        Task {
            let e = await cli.run(["history", "ls", "--limit", "200"], host: host)
            guard launchID == id, readGenerations["history|" + host] == reading, e.succeeded,
                  let records = e.data(as: HistoryList.self)?.records, frames[host] != nil else { return }
            frames[host]?.history = records
            if let status = frames[host], status.reachable != false, status.error == nil { snapshots.save(host: host, status: status) }
        }
    }
    func roster(_ host: String, fresh: Bool = false) async -> (ModelsList, ModelsDefaults) {
        let id = launchID
        if !fresh, let (at, models, defaults) = rosterCache[host], Date().timeIntervalSince(at) < 60 { return (models, defaults) }
        let reading = UUID(); readGenerations["roster|" + host] = reading
        async let modelRead = cli.run(["models", "ls", "--all"], host: host)
        async let defaultRead = cli.run(["models", "defaults"], host: host)
        let (models, defaults) = await (modelRead, defaultRead)
        guard launchID == id, readGenerations["roster|" + host] == reading, !Task.isCancelled else { return (ModelsList(), ModelsDefaults()) }
        if !models.succeeded { show(models, args: ["models", "ls"], host: host) }
        if !defaults.succeeded { show(defaults, args: ["models", "defaults"], host: host) }
        let pair = (models.data(as: ModelsList.self) ?? ModelsList(), defaults.data(as: ModelsDefaults.self) ?? ModelsDefaults())
        if models.succeeded && defaults.succeeded { rosterCache[host] = (Date(), pair.0, pair.1) }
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
        case .host(let id, let status, let timestamp):
            if status.reachable == false, status.units == nil {
                var error = status.error ?? BriefError(code: "unreachable", message: "Machine unreachable")
                error.reachable = false
                apply(.hostError(id: id, error: error, ts: timestamp))
                return
            }
            if let timestamp, let newest = frameTimes[id], timestamp < newest { return }
            if let timestamp { frameTimes[id] = timestamp }
            let reconnected = frames[id]?.reachable == false || frames[id]?.error != nil
            var visible = status
            if visible.history == nil, feedsEnabled, !mock {
                visible.history = frames[id]?.history
                let current = Set((visible.units ?? []).map { $0.unit_id ?? $0.displayName })
                if historyUnits[id] != current { historyUnits[id] = current; reloadHistory(id) }
            }
            if ProcessInfo.processInfo.environment["AIRSHIP_FIRSTRUN"] == "5" { visible.units = []; visible.decisions = []; visible.moves = []; visible.other = []; visible.history = []; visible.capacity?.used = 0; visible.capacity?.heavy_used = 0 }
            for unit in visible.units ?? [] {
                if unit.activity == "idle" { sessions[id + "|" + unit.displayName]?.record("idle.observed") }
            }
            // A completed choose is newer than any frame already in flight.
            for key in Array(clearedDialogs.keys) where key.hasPrefix(id + "|") {
                let target = String(key.dropFirst(id.count + 1))
                let index = visible.units?.firstIndex { $0.displayName == target }
                if let index, visible.units?[index].blocked?.fingerprint == clearedDialogs[key] {
                    visible.units?[index].blocked = nil
                    if visible.units?[index].activity == "needs_you" { visible.units?[index].activity = "unknown" }
                    // Consume the fence and request an authoritative read. Never
                    // hide a genuinely repeated dialog behind a permanent tombstone.
                    clearedDialogs.removeValue(forKey: key)
                    refresh()
                } else { clearedDialogs.removeValue(forKey: key) }
            }
            if let target = terminal, target.host == id {
                if visible.reachable == false || visible.error != nil { laneDetails.invalidate() }
                let previous = unitForDisplay(target)
                if let index = visible.units?.firstIndex(where: { $0.displayName == target.target }),
                   let previous, previous.unit_id == visible.units?[index].unit_id,
                   let revision = previous.conversation_revision,
                   (visible.units?[index].conversation_revision ?? 0) < revision {
                    visible.units?[index] = previous
                }
                if let unit = visible.units?.first(where: { $0.displayName == target.target && ($0.unit_id == nil || previous?.unit_id == nil || $0.unit_id == previous?.unit_id) }) ?? previous {
                    if previous?.conversationBinding != unit.conversationBinding {
                        if TerminalAttachment.processIdentity(previous) != TerminalAttachment.processIdentity(unit) { invalidateTerminalAttachment() }
                        fileDropSurface = UUID()
                        laneDetails.invalidate(); cancelDraftReads(sessions[target.id]); chat.invalidateProjection()
                    }
                    selectedUnit = (target.id, unit)
                    retainedUnits[target.id] = unit
                    selectSession(target, unit: unit)
                }
            }
            let changed = frames[id] != visible
            frames[id] = visible; lastSeen[id] = Date()
            if changed, visible.reachable != false, visible.error == nil { snapshots.save(host: id, status: visible) }
            if let target = terminal, target.host == id, let queue = visible.units?.first(where: { $0.displayName == target.target && $0.unit_id == unitForDisplay(target)?.unit_id })?.queue {
                chat.observeQueue(queue, target: target)
            }
            feedState(true)
            if visible.reachable != false { connectionRecovered(id) }
            if reconnected, visible.reachable != false, visible.error == nil, let target = terminal, target.host == id {
                chat.reconnect(target, store: self)
            }
            if let target = terminal, target.host == id,
               visible.units?.first(where: { $0.displayName == target.target })?.blocked == nil {
                chat.clearDialog()
            }
            notifier.consume(host: id, frame: status, focus: { [weak self] unit in self?.focus(host: id, unit: unit) }, decisionFocus: { [weak self] in self?.revealDecision($0) })
            if let identity = status.framework?.identity, identity != frameworkIdentity[id] {
                frameworkIdentity[id] = identity
                Task { await reloadFramework() }
            }
            Task { await retryAnswers() }
        case .beat(let id, _):
            lastSeen[id] = Date()
            Task { await retryAnswers() }
        case .hostError(let id, let error, let timestamp):
            if let timestamp, let newest = frameTimes[id], timestamp < newest { return }
            if let timestamp { frameTimes[id] = timestamp }
            if frames[id] == nil { frames[id] = HostStatus(id: id) }
            frames[id]?.reachable = error.reachable ?? false; frames[id]?.error = error
            if lastSeen[id] == nil { lastSeen[id] = Date() }
            if terminal?.host == id {
                laneDetails.invalidate()
                if terminalReader.cancelRead() { termEnded = true }
                chat.close(); chat.ended = true
            }
            if pendingSession?.state.host == id { cancelDraftReads(pendingSession) }
        case .resync:
            frameTimes.removeAll()
            lastSeen.removeAll()
        case .final(let e):
            if let snapshot = e.data(as: StatusData.self) {
                for status in snapshot.hosts ?? [] {
                    if let id = status.id { apply(.host(id: id, status: status, ts: snapshot.ts)) }
                }
            }
            if !e.succeeded {
                failConnection(e, args: ["status", "--host", "all", "--watch"])
                if feedFailures == 0 { show(e, args: ["status"]) }
            }
        case .invalid: break
        }
        updateHealth()
        PowerWatch.updateAssertion(store: self)
    }

    func updateHealth(now: Date = Date()) {
        healthTime = now
        let blockedOthers = hosts.reduce(0) { $0 + (frames[$1]?.other ?? []).filter { $0.runtime != nil && $0.blocked != nil }.count }
        let n = decisions.filter { $0.1.status == "open" || $0.1.isDeliveryUnknown }.count + units.filter { $0.1.blocked != nil }.count + blockedOthers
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
            if ["history", "close", "stop"].contains(args.first ?? "") {
                let target = host ?? localConnectionHost
                if historyUnits[target] != nil { reloadHistory(target) }
            }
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
        let hint = e.error?.hint ?? e.error?.details?["inspect"]?.string
        let command = "airship " + Shell.join(CLIArgs.full(args, host: host))
        let msg = message(of: e)
        let failedHost = host ?? e.host ?? localConnectionHost
        let connectionHost = CLIArgs.connectionRead(args) && CLIArgs.connectionFailure(e) ? (failedHost == "local" ? localConnectionHost : failedHost) : nil
        if let connectionHost { feed?.verify(connectionHost) }
        if connectionHost != nil, toast?.error == true, toast?.connectionHost == nil { return }
        setToast(Toast(message: !msg.isEmpty ? msg : e.succeeded ? "Done" : "Command failed", hint: hint, command: e.succeeded ? nil : command, error: !e.succeeded, connectionHost: connectionHost))
    }
    func setToast(_ value: Toast, duration: TimeInterval = 6) {
        toast = value; toastGeneration += 1
        let generation = toastGeneration
        let lifetime = value.error ? max(duration, 12) : duration
        Task { try? await Task.sleep(nanoseconds: UInt64(lifetime * 1_000_000_000)); if generation == toastGeneration { toast = nil } }
    }
    private var shellWindows: [UUID: PlainShellWindow] = [:]
    func openShell(_ host: String, _ target: String, title: String? = nil) {
        guard !mock else { return }
        Task {
            let args = ["attach", target, "--shell", "--dry-run"]
            let result = await cli.run(args, host: host)
            guard active else { return }
            guard result.succeeded else { show(result, args: args, host: host); return }
            // ASSUMED(Open Shell creates an independent window so Chat and agent attachment stay available.)
            let id = UUID()
            let controller = PlainShellWindow(term: TermTarget(host: host, target: target, title: title ?? target, isShell: true), store: self) { [weak store = self] in
                store?.shellWindows.removeValue(forKey: id)
            }
            shellWindows[id] = controller
            controller.showWindow(nil)
            controller.window?.makeKeyAndOrderFront(nil)
        }
    }
    func openTerminal(_ host: String, _ target: String, title: String? = nil, unit: Unit? = nil) {
        let id = host + "|" + target
        let destination = TermTarget(host: host, target: target, title: title ?? target)
        let previous = terminal.flatMap { unitForDisplay($0) }
        let next = unit ?? self.unit(host, target) ?? retainedUnits[id]
        if terminal?.id == id, TerminalAttachment.processIdentity(previous) != TerminalAttachment.processIdentity(next) { invalidateTerminalAttachment() }
        if terminal?.id != id || previous?.conversationBinding != next?.conversationBinding {
            fileDropSurface = UUID()
            if let prior = terminal { cancelDraftReads(sessions[prior.id]) }
            laneDetails.invalidate(); chat.invalidateProjection()
        }
        if historyHit?.host != host || historyHit?.unit != target { historyHit = nil }
        if terminal?.id != id { selectedUnit = nil }
        if let next { selectedUnit = (id, next); retainedUnits[id] = next }
        selectSession(destination, unit: next)
        if destination.isPane { terminalModes[id] = true }
        chat.selectDraft(destination, store: self)
        saveNewDraft(pendingSession)
        cancelDraftReads(pendingSession); pendingSession = nil
        terminal = destination; termEnded = false
    }
    func closeTerminal() { saveNewDraft(pendingSession); cancelDraftReads(pendingSession); if let target = terminal { cancelDraftReads(sessions[target.id]) }; historyHit = nil; chat.find.close(); chat.close(); pendingSession = nil; terminal = nil; termEnded = false }
    func toggleExplorer() { explorerOpen.toggle(); if !mock { UserDefaults.standard.set(explorerOpen, forKey: "explorerOpen") } }
    /// The open unit's folder when it runs on this Mac; the Explorer marks it.
    var terminalFolder: String? {
        guard let t = terminal, inventory.first(where: { $0.id == t.host })?.isLocal == true else { return nil }
        return unit(t.host, t.target)?.dir
    }
    func newAgent(in dir: String) {
        beginNew("agent", host: inventory.first(where: \.isLocal)?.id ?? "local", folder: dir)
    }
    /// Terminal drops capture their destination before asynchronous provider loading or upload.
    func dropFiles(_ urls: [URL]) {
        guard let target = terminal else { return }
        stageFiles(urls, target: target, destination: .terminal)
    }
    func reconnectTerminal() { invalidateTerminalAttachment(); termEnded = false }
    func revealDecision(_ id: String) { focusedDecision = id; if !mock { NSApp.activate(ignoringOtherApps: true) } }
    func focus(host: String, unit: String?) { if let unit { openTerminal(host, unit) }; NSApp.activate(ignoringOtherApps: true) }
    func chooseDialog(host: String, target: String, blocked: Blocked, choice: Int, adoptFirst: Bool = false) async {
        guard let fingerprint = blocked.fingerprint, !blocked.terminalOnly else { return }
        let key = host + "|" + target
        guard answeringDialogs.insert(key).inserted else { return }
        defer { answeringDialogs.remove(key) }
        var managedTarget = target
        if adoptFirst {
            let e = await action(["adopt", target, "--in-place"], host: host, silent: true)
            guard e.succeeded else { return }
            managedTarget = e.data?["unit"]?["name"]?.string ?? e.data?["unit"]?["id"]?.string ?? target
        }
        let args = ["dialog", managedTarget, "--choose", String(choice), "--fingerprint", fingerprint, "--operator"]
        let e = await cli.run(args, host: host)
        if e.succeeded || e.code == "dialog_closed" {
            clearedDialogs[host + "|" + managedTarget] = fingerprint
            if let index = frames[host]?.units?.firstIndex(where: { $0.displayName == managedTarget }),
               frames[host]?.units?[index].blocked?.fingerprint == fingerprint {
                frames[host]?.units?[index].blocked = nil
                if frames[host]?.units?[index].activity == "needs_you" { frames[host]?.units?[index].activity = "unknown" }
            }
            if terminal?.id == key, chat.dialog?.fingerprint == fingerprint { chat.clearDialog() }
        }
        if !e.succeeded { show(e, args: args, host: host) }
        refresh(); updateHealth()
        if e.code == "dialog_changed" || e.code == "dialog_unconfirmed", let active = terminal, active.id == key {
            await chat.readDialog(active, blocked: blocked, store: self)
        }
    }

    func answer(_ decision: Decision, host: String, text: String? = nil, accept: Bool = false) async {
        guard let id = decision.id, !decision.isDeliveryUnknown else { return }
        if decision.action?.kind == "host.add", accept || text == decision.recommendation {
            let result = await approveMachine(decision)
            if !result.succeeded { show(result, args: ["host", "approve", id, "--operator"]) }
            return
        }
        let item = QueuedAnswer(id: id, host: host, text: text, accept: accept)
        if decision.isMoving {
            queueAnswer(item); return
        }
        let e = await action(item.argv, host: host)
        if e.code == "decision_moving" { queueAnswer(item) }
        else if e.succeeded || ["decision_delivery_unknown", "already_answered", "operation_outcome_unknown", "terminal_delivery_unknown"].contains(e.code ?? "") { answers.remove(id, matching: item) }
    }
    private func queueAnswer(_ item: QueuedAnswer) {
        let saved = answers.put(item)
        setToast(Toast(message: saved ? "Queued; sent after the move" : "Answer queued in memory; could not save it for after a quit", hint: saved ? nil : "Keep the app open and check Application Support/Airship permissions.", error: !saved))
    }
    func retryAnswers() async {
        for item in answers.items where !retrying.contains(item.id) {
            if decisions.contains(where: { $0.1.id == item.id && $0.1.isDeliveryUnknown }) {
                answers.remove(item.id, matching: item); continue
            }
            guard answers.items.contains(item), let (host, _) = decisions.first(where: { $0.1.id == item.id && !$0.1.isMoving }) else { continue }
            retrying.insert(item.id)
            let e = await action(item.argv, host: host)
            if e.succeeded || ["decision_delivery_unknown", "already_answered", "operation_outcome_unknown", "terminal_delivery_unknown"].contains(e.code ?? "") { answers.remove(item.id, matching: item) }
            retrying.remove(item.id)
        }
    }
    func beginDrag(_ source: MoveSource) {
        guard drag != source else { return }
        Task {
            try? await Task.sleep(nanoseconds: 300_000_000)
            guard active, drag == nil, NSEvent.pressedMouseButtons & 1 != 0 else { return }
            startDrag(source)
        }
    }
    func startDrag(_ source: MoveSource) {
        dragRead?.cancel()
        drag = source; dropChecks = [:]
        dragRead = Task {
            let e = await cli.run(["move", "check", source.target, "--to", "all"])
            guard active, !Task.isCancelled, drag == source else { return }
            if e.succeeded {
                let report = e.data(as: MoveCheckAll.self)
                dropChecks = (report?.hosts ?? [:]).mapValues { host in
                    var host = host
                    host.checks = (report?.source?.checks ?? []) + (host.checks ?? [])
                    if host.checks?.contains(where: { $0.grade == "fail" }) == true { host.verdict = "fail" }
                    return host
                }
            }
            let unchecked = HostCheck(verdict: "fail", headline: e.succeeded ? "This machine did not answer the move check" : e.error?.message ?? "Move check failed")
            for host in hosts where host != source.host && dropChecks[host] == nil { dropChecks[host] = unchecked }
        }
        Task {
            while active, drag == source {
                try? await Task.sleep(nanoseconds: 250_000_000)
                guard NSEvent.pressedMouseButtons & 1 == 0 else { continue }
                try? await Task.sleep(nanoseconds: 500_000_000)
                if drag == source, NSEvent.pressedMouseButtons & 1 == 0 { endDrag() }
            }
        }
    }
    func endDrag() { dragRead?.cancel(); dragRead = nil; drag = nil; dropChecks = [:] }
    func drop(_ source: MoveSource, to host: String) {
        guard source.host != host else { endDrag(); return }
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
    func wake() {
        laneDetails.invalidate()
        updateHealth()
        if feed == nil { recoverConnection() } else { feed?.restart() }
    }
    func visibility(_ visible: Bool, locked: Bool = false) {
        chatVisible = visible && !locked
        if !chatVisible { chat.close() }
        let desired = IntervalPolicy.desired(visible: visible, locked: locked)
        if let feed { feed.setInterval(desired) } else { feedInterval = desired }
    }
    func refresh() { feed?.refresh() }
    func shutdown() { active = false; dragRead?.cancel(); dragRead = nil; invalidateTerminalAttachment(); saveNewDraft(pendingSession); cancelDraftReads(pendingSession); for session in sessions.values { cancelDraftReads(session) }; chat.close(); launchID = UUID(); feed?.stop(); feed = nil; feedUp = false; notifier.flush(); snapshots.flush(); PowerWatch.releaseAssertion() }
}
