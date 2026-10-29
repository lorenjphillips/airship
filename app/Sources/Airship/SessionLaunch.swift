import SwiftUI
import AppKit

struct CreateState {
    var kind = "agent"
    var name = ""
    var host = "local"
    var runtime = ""
    var cwd = ""
    var prompt = ""
    var worktree = false
    var role = ""
    var ref = ""
    var tier = ""
    var flags: Set<String> = []
    var command: [String] = []
    var model = ModelSelection()
    func argv() -> [String] {
        if kind == "lane" {
            if role.isEmpty { return ["lane", "run", name, "--host", host, "--json", "--"] + command }
            return ["lane", role] + (ref.isEmpty ? [] : [ref]) + ["--host", host] + (tier.isEmpty ? [] : ["--tier", tier]) + flags.sorted().map { "--" + $0 } + model.flags
        }
        var a = ["start"] + (name.isEmpty ? [] : [name]) + ["--role", kind, "--host", host]
        if !runtime.isEmpty { a += ["--runtime", runtime] }
        if prompt.isEmpty { a += ["--idle"] }
        if !cwd.isEmpty { a += ["--cwd", cwd] }
        if !prompt.isEmpty { a += ["--prompt", prompt] }
        if worktree { a += ["--worktree"] }
        return a + model.flags
    }
}

/// Folders new agents started in, per host, most recent first (app.md §12): the Folder field's recents menu.
enum RecentFolders {
    static let keep = 8
    private static func key(_ host: String) -> String { "recentFolders." + host }

    static func list(host: String, defaults: UserDefaults = .standard) -> [String] { defaults.stringArray(forKey: key(host)) ?? [] }

    static func use(_ dir: String, host: String, defaults: UserDefaults = .standard) {
        let list = [dir] + Self.list(host: host, defaults: defaults).filter { $0 != dir }
        defaults.set(Array(list.prefix(keep)), forKey: key(host))
    }
}

/// A fresh session remains replaceable only until input may have reached its runtime.
@MainActor @Observable final class SessionLaunch {
    var state: CreateState
    private(set) var timings: [(step: String, at: Date)] = [("new", Date())]
    func record(_ step: String) {
        if !timings.contains(where: { $0.step == step }) { timings.append((step, Date())) }
    }
    var target: TermTarget?
    var busy = false
    var submitted = false
    var expanded = true
    var failure: Envelope?
    var command: [String] = []
    var retryState: CreateState?
    var message = ""
    var roster = ModelsList()
    var defaults = ModelsDefaults()
    var resolvedModel = ModelSelection()
    var laneOpen = false
    var previewPopover = false
    var rememberRuntime = false
    init(_ state: CreateState) { self.state = state }
    var editable: Bool { !submitted && !busy }
    func markSubmitted() {
        guard !submitted else { return }
        submitted = true; expanded = false
    }
}

@MainActor extension AirshipStore {
    func beginNew(_ kind: String = "orchestrator", host: String? = nil, folder: String? = nil) {
        guard !launchBusy else { return }
        let chosen = host ?? ShellActions.currentHost(self) ?? inventory.first(where: \.isLocal)?.id
            ?? hosts.first(where: { frames[$0]?.reachable != false && (frames[$0]?.capacity?.used ?? 0) < (frames[$0]?.capacity?.slots ?? 1) }) ?? "local"
        let selected = ShellActions.currentUnit(self).flatMap { $0.0 == chosen ? $0.1.dir : nil }
        sheet = nil; paletteOpen = false
        if settingsOpen {
            settingsOpen = false
            if !mock { ShellSettingsWindow.shared.set(open: false, store: self); ShellState.shared.mainWindow?.makeKeyAndOrderFront(nil) }
        }
        let draft = SessionLaunch(CreateState(kind: kind, host: chosen, cwd: folder ?? selected ?? ""))
        pendingSession = draft
        chat.close()
        terminal = nil
        ShellState.shared.selection = nil
        ShellState.shared.terminalAutofocus = true
        if kind == "lane" {
            draft.state.role = framework.laneRoles.first?.name ?? ""
            draft.laneOpen = true
        } else if mock { draft.message = "Preview · no session started" }
        else {
            launchQueued = true
            Task { defer { launchQueued = false }; await startSession(draft, resolve: true) }
        }
    }

    var launchBusy: Bool { launchQueued || pendingSession?.busy == true || sessions.values.contains { $0.busy } }

    func startSession(_ draft: SessionLaunch, resolve: Bool = false) async {
        guard !draft.busy, !draft.submitted else { return }
        // Preview controls may change synthetic state but can never start or stop a unit.
        guard !mock else { return }
        draft.busy = true; draft.failure = nil; draft.message = "Starting…"
        defer { draft.busy = false }
        if resolve {
            let host = draft.state.host
            draft.record("config.begin")
            let config = await cli.run(["config", "get"])
            draft.record("config.end")
            guard config.succeeded else {
                draft.command = ["config", "get"]; draft.failure = config; draft.message = ""; return
            }
            let cfg = config.data?["config"]
            let remembered = sessionPreferences.string(forKey: "newRuntime." + host)
            let configured = cfg?["defaults"]?[draft.state.kind + "_runtime"]?.string
            if let runtime = remembered ?? configured {
                draft.state.runtime = runtime
            } else {
                draft.record("roster.begin")
                let (roster, defaults) = await sessionRoster(host)
                draft.record("roster.end")
                draft.roster = roster; draft.defaults = defaults
                let installed = roster.hosts?.first(where: { $0.id == host })?.runtimes ?? [:]
                draft.state.runtime = installed.keys.sorted().first(where: { installed[$0]?.installed == true && installed[$0]?.logged_in != false })
                    ?? defaults.role_runtimes?[draft.state.kind] ?? ""
            }
            if let saved = sessionPreferences.data(forKey: "newModel." + host + "." + draft.state.runtime),
               let model = try? JSONDecoder().decode(ModelSelection.self, from: saved) { draft.state.model = model }
            if draft.state.cwd.isEmpty {
                let repos = cfg?["hosts"]?[host]?["repos"]?.object ?? [:]
                draft.state.cwd = repos.keys.sorted().compactMap { repos[$0]?.string }.first
                    ?? RecentFolders.list(host: host, defaults: sessionPreferences).first ?? "~"
            }
        }
        draft.command = draft.state.argv()
        draft.record("start.begin")
        let result = await cli.run(draft.command)
        draft.record("start.end")
        refresh()
        guard result.succeeded else { draft.failure = result; draft.message = ""; return }
        guard let unit = result.data?["unit"], let decoded = result.data(as: StartSessionResult.self)?.unit,
              let host = decoded.host ?? (unit["id"]?.string?.split(separator: ":").count == 2 ? unit["id"]?.string?.split(separator: ":").first.map(String.init) : nil),
              let name = decoded.name ?? decoded.id?.split(separator: ":").last.map(String.init) else {
            // A successful start with an unreadable response must never be retried blindly.
            draft.submitted = true
            draft.failure = .local("start_response", "Started, but the session address was missing", hint: "Refresh the sidebar and open the new session there.")
            draft.message = ""; return
        }
        draft.retryState = nil
        draft.resolvedModel = ModelSelection(model: decoded.model ?? "", effort: decoded.effort ?? "", context: decoded.ctx_limit.map(String.init) ?? "", provider: decoded.provider ?? "")
        draft.state.name = name; draft.state.host = host
        draft.state.runtime = decoded.runtime ?? (draft.state.kind == "lane" ? "" : draft.state.runtime)
        draft.state.cwd = decoded.dir ?? draft.state.cwd
        let target = TermTarget(host: host, target: name, title: name)
        draft.target = target
        let shouldOpen = pendingSession === draft || terminal == draft.target
        sessions[target.id] = draft
        if frames[host] == nil { frames[host] = HostStatus(id: host) }
        if let index = frames[host]?.units?.firstIndex(where: { $0.displayName == name }) {
            frames[host]?.units?[index] = decoded
        } else {
            if frames[host]?.units == nil { frames[host]?.units = [] }
            frames[host]?.units?.append(decoded)
        }
        if pendingSession === draft { pendingSession = nil }
        // Retain the CLI's resolved values for the chips, leaving overrides empty.
        draft.message = ""
        if draft.state.kind == "lane" { draft.markSubmitted() }
        if draft.rememberRuntime { sessionPreferences.set(draft.state.runtime, forKey: "newRuntime." + host) }
        if draft.state.kind != "lane" {
            if let data = try? JSONEncoder().encode(draft.state.model) { sessionPreferences.set(data, forKey: "newModel." + host + "." + draft.state.runtime) }
            RecentFolders.use(draft.state.cwd, host: host, defaults: sessionPreferences)
        }
        guard shouldOpen else { return }
        ShellState.shared.terminalAutofocus = true
        ShellState.shared.selection = .unit(host: host, name: name)
        openTerminal(host, name)
        draft.record("chat.open")
        // Model menus are optional after a configured launch. They never gate Chat.
        if resolve && !draft.timings.contains(where: { $0.step == "roster.end" }) {
            Task {
                draft.record("roster.begin")
                let pair = await sessionRoster(host)
                draft.roster = pair.0; draft.defaults = pair.1
                draft.record("roster.end")
            }
        }
        NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
    }

    func sessionRoster(_ host: String) async -> (ModelsList, ModelsDefaults) {
        await roster(host)
    }

    func replaceSession(_ draft: SessionLaunch, with next: CreateState) async {
        guard draft.editable, !mock else { return }
        // Input observation is synchronous on the main actor; disable/detach the surface before awaiting stop.
        draft.busy = true; draft.failure = nil; draft.message = "Changing session…"
        if let target = draft.target {
            if let unit = units.first(where: { $0.0 == target.host && $0.1.displayName == target.target })?.1,
               unit.activity == "working" || unit.last_message?.isEmpty == false {
                draft.markSubmitted(); draft.busy = false; draft.message = "Session underway"
                openTerminal(target.host, target.target); return
            }
            if terminal == target { terminal = nil }
            pendingSession = draft
            let readArgs = ["show", target.target]
            let observed = await cli.run(readArgs, host: target.host)
            guard observed.succeeded else {
                draft.command = CLIArgs.full(readArgs, host: target.host); draft.failure = observed
                draft.message = ""; draft.busy = false; draft.retryState = next; return
            }
            if let unit = observed.data(as: StartSessionResult.self)?.unit,
               unit.activity == "working" || unit.last_message?.isEmpty == false {
                draft.markSubmitted(); draft.busy = false; draft.message = "Session underway"
                openTerminal(target.host, target.target); return
            }
            let args = ["stop", target.target]
            let stopped = await cli.run(args, host: target.host)
            refresh()
            guard stopped.succeeded else {
                draft.command = CLIArgs.full(args, host: target.host); draft.failure = stopped
                draft.message = ""; draft.busy = false
                // Keep the original session identity and require stop to succeed before any retry.
                draft.retryState = next
                return
            }
            sessions.removeValue(forKey: target.id)
            draft.target = nil
        }
        let resolveDefaults = draft.state.host != next.host || draft.state.kind != next.kind || next.runtime.isEmpty
        draft.state = next; draft.state.name = ""
        draft.busy = false
        if next.kind == "lane", next.role.isEmpty || (framework.laneRoles.first(where: { $0.name == next.role })?.ref?.type != "none" && framework.laneRoles.first(where: { $0.name == next.role })?.accepts(ref: next.ref) != true) {
            draft.laneOpen = true; draft.message = ""; return
        }
        await startSession(draft, resolve: resolveDefaults)
    }

    func retrySession(_ draft: SessionLaunch, host: String? = nil, runtime: String? = nil) {
        var next = draft.retryState ?? draft.state
        if let host { next.host = host; next.cwd = ""; next.runtime = ""; next.model = ModelSelection() }
        if let runtime { next.runtime = runtime; next.model = ModelSelection(); draft.rememberRuntime = true }
        if host != nil { draft.rememberRuntime = false }
        Task {
            if draft.target != nil { await replaceSession(draft, with: next) }
            else { draft.state = next; draft.state.name = ""; await startSession(draft, resolve: host != nil) }
        }
    }
}

private struct StartSessionResult: Decodable { var unit: Unit? }
