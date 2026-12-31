import AppKit
import SwiftUI
import GhosttyTerminal

struct LiveStep: Codable {
    var name: String
    var ok: Bool
    var ms: Double?
    var budget_ms: Double?
    var slow: Bool
    var detail: String
}

struct LiveReport: Codable {
    var schema = "airship-live-check/1"
    var started: Double
    var finished: Double = 0
    var ok = false
    var clean = false
    var pid = Int(getpid())
    var cli = ""
    var local = ""
    var steps: [LiveStep] = []
    var metrics: [String: Double] = [:]
}

struct LiveUnit: Equatable {
    let host: String
    let name: String
    var id: String { host + "|" + name }
    var label: String { host + ":" + name }
}

struct LiveSession {
    let host: String
    let runtime: String
    let cwd: String
}

struct LiveConfig {
    let report: URL
    let units: [LiveUnit]
    let dead: String?
    let sessions: [LiveSession]
    let query: String
    let shots: URL?
    let idle: Double
    let only: Set<String>
    let priming: Bool

    init?(env: [String: String]) {
        guard let path = env["AIRSHIP_LIVE_CHECK"], path.hasPrefix("/") else { return nil }
        report = URL(fileURLWithPath: path)
        units = Self.list(env["AIRSHIP_LIVE_UNITS"]).compactMap { item in
            let parts = item.split(separator: ":", maxSplits: 1).map(String.init)
            return parts.count == 2 ? LiveUnit(host: parts[0], name: parts[1]) : nil
        }
        dead = env["AIRSHIP_LIVE_DEAD_HOST"].flatMap { $0.isEmpty ? nil : $0 }
        sessions = Self.list(env["AIRSHIP_LIVE_NEW"]).compactMap { item in
            let parts = item.split(separator: ":", maxSplits: 2).map(String.init)
            return parts.count == 3 ? LiveSession(host: parts[0], runtime: parts[1], cwd: parts[2]) : nil
        }
        query = env["AIRSHIP_LIVE_QUERY"] ?? ""
        shots = env["AIRSHIP_LIVE_SHOTS"].flatMap { $0.hasPrefix("/") ? URL(fileURLWithPath: $0, isDirectory: true) : nil }
        idle = env["AIRSHIP_LIVE_IDLE"].flatMap(Double.init) ?? 60
        only = Set(Self.list(env["AIRSHIP_LIVE_ONLY"]))
        priming = env["AIRSHIP_LIVE_PRIME"] == "1"
    }

    private static func list(_ value: String?) -> [String] {
        (value ?? "").split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
    }
}

@MainActor final class LiveCheck {
    static private(set) var current: LiveCheck?
    let store: AirshipStore
    let config: LiveConfig
    var report: LiveReport
    let processStart: Double
    let token: String
    var baseline: [String: Date] = [:]
    var cachedUnits = 0
    var created: [LiveUnit] = []

    static func begin(_ store: AirshipStore) {
        guard current == nil, !store.mock, let config = LiveConfig(env: ProcessInfo.processInfo.environment) else { return }
        let check = LiveCheck(store: store, config: config)
        current = check
        Task { await check.run() }
        Task {
            try? await Task.sleep(for: .seconds(1500))
            check.record("watchdog", ok: false, detail: "live check exceeded 25 minutes")
            check.finish()
        }
    }

    init(store: AirshipStore, config: LiveConfig) {
        self.store = store
        self.config = config
        processStart = LiveMetrics.processStart()
        report = LiveReport(started: processStart)
        token = String(UUID().uuidString.prefix(6)).uppercased()
        baseline = store.lastSeen
        cachedUnits = store.units.count
    }

    var now: Double { Date().timeIntervalSince1970 }
    var sinceLaunch: Double { (now - processStart) * 1000 }
    var local: String { store.localConnectionHost }
    var liveHosts: [String] {
        var seen = Set<String>()
        return config.units.map(\.host).filter { seen.insert($0).inserted }
    }

    func runs(_ phase: String) -> Bool { config.only.isEmpty || config.only.contains(phase) }

    func run() async {
        await launch()
        if runs("terminal") { await terminals() }
        if runs("chat") { await chats() }
        if runs("send") { await sends() }
        if runs("drop") { await drops() }
        if runs("new") { await sessions() }
        if runs("recovery") { await recovery() }
        if runs("idle") { await idle() }
        finish()
    }

    func record(_ name: String, ok: Bool, ms: Double? = nil, budget: Double? = nil, detail: String = "") {
        let slow = ok && ms.map { value in budget.map { value > $0 } ?? false } == true
        report.steps.append(LiveStep(name: name, ok: ok, ms: ms.map { ($0 * 10).rounded() / 10 }, budget_ms: budget, slow: slow, detail: detail))
        save()
    }

    func wait(_ timeout: Double, every: Double = 0.02, _ condition: () -> Bool) async -> Double? {
        let start = now
        while true {
            if condition() { return (now - start) * 1000 }
            if now - start > timeout { return nil }
            try? await Task.sleep(for: .milliseconds(Int(every * 1000)))
        }
    }

    func pause(_ seconds: Double) async { try? await Task.sleep(for: .milliseconds(Int(seconds * 1000))) }

    func unit(_ unit: LiveUnit) -> Unit? { store.unit(unit.host, unit.name) }

    func pick(local wanted: Bool, runtime: String) -> LiveUnit? {
        config.units.first { ($0.host == local) == wanted && unit($0)?.runtime == runtime }
    }

    func select(_ unit: LiveUnit, terminal: Bool) {
        ShellState.shared.activate(RowID.unit(host: unit.host, name: unit.name).key, store, focusTerminal: true)
        if let target = store.terminal, target.id == unit.id, store.showsTerminal(target) != terminal { store.terminalModes[target.id] = terminal }
    }

    func attached(_ unit: LiveUnit) -> AttachedTerminal? { store.terminals.peek(unit.id) }

    func screen(_ unit: LiveUnit) -> String { attached(unit)?.screenText() ?? "" }

    func firstBytes(_ unit: LiveUnit, timeout: Double = 20) async -> Double? {
        await wait(timeout, every: 0.05) {
            guard let terminal = attached(unit), !terminal.ended, terminal.view.window != nil else { return false }
            let text = terminal.screenText()
            return !text.contains("Press any key to close") && text.split(separator: "\n").contains { !$0.hasPrefix("Last login") && !$0.trimmingCharacters(in: .whitespaces).isEmpty }
        }
    }

    func paneShown(_ unit: LiveUnit, timeout: Double = 20) async -> (ms: Double?, marker: String) {
        let start = now
        var marker = ""
        while now - start < timeout {
            let lines = (await peek(unit)).map { $0.trimmingCharacters(in: .whitespaces) }.filter { $0.count >= 8 && $0.contains(where: \.isLetter) }
            let text = screen(unit)
            let alive = attached(unit).map { !$0.ended } ?? false
            if alive, !text.contains("Press any key to close"), let hit = lines.last(where: { text.contains($0) }) { return ((now - start) * 1000, String(hit.prefix(40))) }
            marker = String((lines.last ?? "").prefix(40))
            await pause(0.1)
        }
        return (nil, marker)
    }

    func peek(_ unit: LiveUnit, lines: Int = 30) async -> [String] {
        let result = await store.cli.run(["peek", unit.name, "--lines", String(lines)], host: unit.host)
        return (result.data?["lines"]?.array ?? []).compactMap(\.string)
    }

    func transcript(_ unit: LiveUnit, tail: Int = 200) async -> [TranscriptEvent]? {
        let result = await store.cli.run(["transcript", unit.name, "--tail", String(tail)], host: unit.host)
        let name = "transcript.read." + unit.label
        let page = result.succeeded ? result.data(as: TranscriptPage.self) : nil
        guard let events = page?.events, page?.reason == nil else {
            let detail = [result.code, result.error?.message, result.error?.hint, page?.reason].compactMap { $0 }.joined(separator: " · ")
            record(name, ok: false, detail: detail.isEmpty ? "no transcript in the reply" : detail)
            return nil
        }
        record(name, ok: true, detail: events.count == 1 ? "1 event" : "\(events.count) events")
        return events
    }

    func chatLoaded(_ unit: LiveUnit, timeout: Double = 30) async -> Double? {
        await wait(timeout) {
            guard store.terminal?.id == unit.id, let target = store.terminal, !store.showsTerminal(target), !store.chat.loading else { return false }
            return !store.chat.history.items.isEmpty || store.chat.unavailable != nil || store.chat.failure != nil
        }
    }

    func assistantSaid(_ text: String) -> Bool {
        store.chat.history.items.contains { $0.event.kind == "assistant" && ($0.event.text ?? "").contains(text) }
    }

    func clearSelection() async {
        guard config.shots != nil, let target = store.terminal, store.showsTerminal(target), let terminal = store.terminals.peek(target.id) else { return }
        let state = ThemeState.shared
        terminal.view.controller?.setTheme(TerminalTheme(light: state.resolved(dark: false).terminal.configuration(selection: false),
                                                         dark: state.resolved(dark: true).terminal.configuration(selection: false)))
        await pause(0.25)
    }

    func snapshot(_ name: String) {
        guard let directory = config.shots else { return }
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        var index = 0
        let main = ShellState.shared.mainWindow
        for window in NSApp.windows where window.isVisible && (window === main || window.contentView != nil && window.frame.width > 80) {
            guard let content = window.contentView else { continue }
            let view = window === main ? content.superview ?? content : content
            view.layoutSubtreeIfNeeded()
            guard let bitmap = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { continue }
            view.cacheDisplay(in: view.bounds, to: bitmap)
            let suffix = window === main ? "" : "-\(index + 1)"
            if window !== main { index += 1 }
            try? bitmap.representation(using: .png, properties: [:])?.write(to: directory.appendingPathComponent("live-\(name)\(suffix).png"))
        }
    }

    func save() {
        var copy = report
        copy.finished = now
        copy.cli = store.cliVersion
        copy.local = local
        copy.ok = !copy.steps.isEmpty && copy.steps.allSatisfy(\.ok)
        copy.clean = copy.ok && !copy.steps.contains(where: \.slow)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        guard let data = try? encoder.encode(copy) else { return }
        try? FileManager.default.createDirectory(at: config.report.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? data.write(to: config.report, options: .atomic)
    }

    func finish() {
        save()
        let ok = !report.steps.isEmpty && report.steps.allSatisfy(\.ok)
        store.shutdown()
        exit(ok ? 0 : 1)
    }
}

enum LiveMetrics {
    static func processStart() -> Double {
        var info = kinfo_proc()
        var size = MemoryLayout<kinfo_proc>.stride
        var name: [Int32] = [CTL_KERN, KERN_PROC, KERN_PROC_PID, getpid()]
        guard sysctl(&name, 4, &info, &size, nil, 0) == 0 else { return Date().timeIntervalSince1970 }
        let started = info.kp_proc.p_starttime
        return Double(started.tv_sec) + Double(started.tv_usec) / 1_000_000
    }

    static func cpuSeconds() -> Double {
        var usage = rusage()
        getrusage(RUSAGE_SELF, &usage)
        func seconds(_ value: timeval) -> Double { Double(value.tv_sec) + Double(value.tv_usec) / 1_000_000 }
        return seconds(usage.ru_utime) + seconds(usage.ru_stime)
    }

    static func footprintMB() -> Double {
        var info = task_vm_info_data_t()
        var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<integer_t>.size)
        let result = withUnsafeMutablePointer(to: &info) { pointer in
            pointer.withMemoryRebound(to: integer_t.self, capacity: Int(count)) { task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count) }
        }
        return result == KERN_SUCCESS ? Double(info.phys_footprint) / 1_048_576 : 0
    }

    static func children() async -> [(pid: Int32, cpu: Double, command: String)] {
        let result = await Shell.run("/bin/ps", ["-axo", "pid=,ppid=,time=,command="], timeout: 5)
        let parent = String(getpid())
        return String(decoding: result.out, as: UTF8.self).split(separator: "\n").compactMap { line in
            let parts = line.split(separator: " ", maxSplits: 3, omittingEmptySubsequences: true).map(String.init)
            guard parts.count == 4, parts[1] == parent, let pid = Int32(parts[0]) else { return nil }
            let fields = parts[2].split(separator: ":").compactMap { Double($0) }
            let cpu = fields.reduce(0) { $0 * 60 + $1 }
            return (pid, cpu, parts[3])
        }
    }
}
