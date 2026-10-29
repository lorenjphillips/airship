import SwiftUI
import AppKit

struct CreateState: Codable {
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
    func argv(plainSession: Bool = false) -> [String] {
        if kind == "lane" && !plainSession {
            if role.isEmpty { return ["lane", "run", name, "--host", host, "--json", "--"] + command }
            var args = ["lane", role]
            if !ref.isEmpty { args.append(ref) }
            args += ["--host", host]
            if !tier.isEmpty { args += ["--tier", tier] }
            if !runtime.isEmpty { args += ["--runtime", runtime] }
            args += flags.sorted().map { "--" + $0 }
            return args + model.flags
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
    var text = ""
    var pendingText = ""
    var awaitingSince: Date?
    var startInTerminal = false
    var resolving = false
    var resolveGeneration = 0
    var resolution: Task<Void, Never>?
    var folderExplicit = false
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
    var frameworkDispatch = false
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
        sheet = nil; paletteOpen = false
        if settingsOpen {
            settingsOpen = false
            if !mock { ShellSettingsWindow.shared.set(open: false, store: self); ShellState.shared.mainWindow?.makeKeyAndOrderFront(nil) }
        }
        if let draft = pendingSession, draft.target == nil {
            var next = draft.state
            if next.kind != kind { next.kind = kind; next.host = defaultDraftHost(kind) }
            if let host { next.host = host }
            if let folder { next.cwd = folder; draft.folderExplicit = true }
            editDraft(draft, next)
            ShellState.shared.terminalAutofocus = true
            NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
            return
        }
        let chosen = host ?? defaultDraftHost(kind)
        let selected = ShellActions.currentUnit(self).flatMap { $0.0 == chosen && folderAllowed($0.1.dir ?? "", host: chosen) ? $0.1.dir : nil }
        let draft = SessionLaunch(CreateState(kind: kind, host: chosen, cwd: folder ?? selected ?? ""))
        if !mock, host == nil, folder == nil, let data = sessionPreferences.data(forKey: "newDraft.v1"),
           let saved = try? JSONDecoder().decode(NewSessionDraft.self, from: data) {
            draft.state = saved.state; draft.state.kind = kind; draft.text = saved.text
            if saved.state.kind != kind {
                draft.state.host = chosen; draft.state.runtime = ""; draft.state.model = ModelSelection()
                if !saved.folderExplicit { draft.state.cwd = "" }
            }
            draft.folderExplicit = saved.folderExplicit
            if !hosts.contains(draft.state.host) && draft.state.host != chosen {
                draft.state.host = chosen; draft.state.cwd = ""; draft.state.runtime = ""; draft.state.model = ModelSelection()
            }
            if !draft.folderExplicit && !folderAllowed(draft.state.cwd, host: draft.state.host) { draft.state.cwd = "" }
        }
        draft.folderExplicit = folder != nil || draft.folderExplicit
        pendingSession = draft
        chat.close()
        terminal = nil
        ShellState.shared.selection = nil
        ShellState.shared.terminalAutofocus = true
        if kind == "lane" { draft.state.role = framework.laneRoles.first?.name ?? ""; draft.laneOpen = true }
        scheduleDraftResolution(draft)
    }

    func defaultDraftHost(_ kind: String) -> String {
        if let saved = sessionPreferences.string(forKey: "newHost." + kind), hosts.contains(saved) { return saved }
        return inventory.first(where: \.isLocal)?.id ?? "local"
    }

    func folderAllowed(_ path: String, host: String) -> Bool {
        func normalized(_ value: String) -> String { (value as NSString).standardizingPath }
        let path = normalized(path)
        return !path.isEmpty && !path.contains("/.airship/worktrees/") && !units.contains {
            $0.0 == host && !$0.1.isFinished && ($0.1.roleName == "lane" || $0.1.owns_worktree == true) && normalized($0.1.dir ?? "") == path
        }
    }

    func saveNewDraft(_ draft: SessionLaunch?) {
        guard !mock, let draft, draft.target == nil else { return }
        if let data = try? JSONEncoder().encode(NewSessionDraft(state: draft.state, text: draft.text, folderExplicit: draft.folderExplicit)) {
            sessionPreferences.set(data, forKey: "newDraft.v1")
        }
    }

    func scheduleDraftResolution(_ draft: SessionLaunch) {
        draft.resolveGeneration += 1
        let generation = draft.resolveGeneration
        draft.resolution = Task { await resolveDraft(draft, generation: generation) }
    }

    func editDraft(_ draft: SessionLaunch, _ next: CreateState) {
        guard draft.target == nil, draft.editable else { return }
        let old = draft.state
        var next = next
        if old.host != next.host || old.kind != next.kind {
            next.runtime = ""; next.model = ModelSelection()
            if !draft.folderExplicit { next.cwd = "" }
        } else if old.cwd != next.cwd { draft.folderExplicit = true }
        if old.runtime != next.runtime && old.host == next.host && old.kind == next.kind {
            next.model = ModelSelection(); draft.rememberRuntime = true
            if let saved = sessionPreferences.data(forKey: "newModel." + next.host + "." + next.runtime),
               let model = try? JSONDecoder().decode(ModelSelection.self, from: saved) { next.model = model }
        }
        draft.state = next
        draft.laneOpen = next.kind == "lane"
        if draft.laneOpen && draft.state.role.isEmpty { draft.state.role = framework.laneRoles.first?.name ?? "" }
        // A newer snapshot invalidates every in-flight resolver, including model/folder edits.
        scheduleDraftResolution(draft)
        saveNewDraft(draft)
    }

    func resolveDraft(_ draft: SessionLaunch, generation: Int? = nil) async {
        let generation = generation ?? draft.resolveGeneration
        let host = draft.state.host, kind = draft.state.kind
        var state = draft.state
        let needsRuntime = state.runtime.isEmpty
        draft.resolving = true; draft.failure = nil
        defer { if draft.resolveGeneration == generation { draft.resolving = false } }
        draft.record("config.begin")
        let config = await cli.run(["config", "get"])
        draft.record("config.end")
        guard draft.resolveGeneration == generation, draft.target == nil else { return }
        if !config.succeeded { draft.command = ["config", "get"]; draft.failure = config }
        let cfg = config.data?["config"]
        if state.runtime.isEmpty {
            state.runtime = sessionPreferences.string(forKey: "newRuntime." + host)
                ?? cfg?["defaults"]?[kind + "_runtime"]?.string ?? ""
        }
        draft.record("roster.begin")
        let pair = await sessionRoster(host)
        guard draft.resolveGeneration == generation, draft.target == nil else { return }
        draft.record("roster.end")
        draft.roster = pair.0; draft.defaults = pair.1
        if state.runtime.isEmpty {
            let installed = pair.0.hosts?.first(where: { $0.id == host })?.runtimes ?? [:]
            state.runtime = installed.keys.sorted().first(where: { installed[$0]?.installed == true && installed[$0]?.logged_in != false })
                ?? pair.1.role_runtimes?[kind] ?? ""
        }
        if needsRuntime, state.model == ModelSelection(), let saved = sessionPreferences.data(forKey: "newModel." + host + "." + state.runtime),
           let model = try? JSONDecoder().decode(ModelSelection.self, from: saved) { state.model = model }
        if state.cwd.isEmpty {
            let repos = cfg?["hosts"]?[host]?["repos"]?.object ?? [:]
            state.cwd = (repos.keys.sorted().compactMap { repos[$0]?.string } + RecentFolders.list(host: host, defaults: sessionPreferences))
                .first(where: { folderAllowed($0, host: host) }) ?? "~"
        }
        draft.state.runtime = state.runtime; draft.state.cwd = state.cwd; draft.state.model = state.model
        saveNewDraft(draft)
    }

    func launchDraft(_ draft: SessionLaunch, terminal: Bool = false) async {
        guard draft.target == nil, draft.editable, !launchQueued,
              terminal || !draft.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        guard !mock else { return }
        launchQueued = true
        defer { launchQueued = false }
        // Freeze the chosen values while awaiting the read-only resolver.
        draft.busy = true
        await draft.resolution?.value
        draft.busy = false
        let text = draft.text
        draft.startInTerminal = terminal
        draft.pendingText = terminal ? "" : text
        draft.laneOpen = false
        sessionPreferences.removeObject(forKey: "newDraft.v1")
        // ASSUMED(First Send creates a plain session for every kind; Start lane retains framework dispatch.)
        await startSession(draft, plainSession: true)
        guard let target = draft.target else {
            draft.pendingText = ""; draft.laneOpen = draft.state.kind == "lane"; saveNewDraft(draft); return
        }
        chat.keepFirstDraft(text, target: target, store: self)
        draft.text = ""
        if terminal || text.hasPrefix("/") {
            draft.pendingText = ""
            return
        }
        draft.awaitingSince = Date()
        await chat.sendFirst(target, text: text, store: self)
    }

    var launchBusy: Bool { launchQueued || pendingSession?.busy == true || sessions.values.contains { $0.busy } }

    func startSession(_ draft: SessionLaunch, resolve: Bool = false, plainSession: Bool = false) async {
        guard !draft.busy, !draft.submitted else { return }
        // Preview controls may change synthetic state but can never start or stop a unit.
        guard !mock else { return }
        draft.busy = true; draft.failure = nil; draft.message = "Starting…"
        defer { draft.busy = false }
        if resolve { await resolveDraft(draft) }
        draft.message = "Starting " + RuntimeName.label(draft.state.runtime) + " on " + label(draft.state.host) + "…"
        draft.frameworkDispatch = draft.state.kind == "lane" && !plainSession
        draft.command = draft.state.argv(plainSession: plainSession)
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
        sessionPreferences.set(host, forKey: "newHost." + draft.state.kind)
        // Retain the CLI's resolved values for the chips, leaving overrides empty.
        draft.message = ""
        if draft.state.kind == "lane" && !plainSession { draft.markSubmitted() }
        if draft.rememberRuntime { sessionPreferences.set(draft.state.runtime, forKey: "newRuntime." + host) }
        if draft.state.kind != "lane" || plainSession {
            if let data = try? JSONEncoder().encode(draft.state.model) { sessionPreferences.set(data, forKey: "newModel." + host + "." + draft.state.runtime) }
            if folderAllowed(draft.state.cwd, host: host) { RecentFolders.use(draft.state.cwd, host: host, defaults: sessionPreferences) }
        }
        guard shouldOpen else { return }
        ShellState.shared.terminalAutofocus = true
        ShellState.shared.selection = .unit(host: host, name: name)
        terminalModes[target.id] = draft.startInTerminal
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
        await startSession(draft, resolve: resolveDefaults, plainSession: !draft.frameworkDispatch)
    }

    func retrySession(_ draft: SessionLaunch, host: String? = nil, runtime: String? = nil) {
        var next = draft.retryState ?? draft.state
        if let host { next.host = host; next.cwd = ""; next.runtime = ""; next.model = ModelSelection() }
        if let runtime { next.runtime = runtime; next.model = ModelSelection(); draft.rememberRuntime = true }
        if host != nil { draft.rememberRuntime = false }
        Task {
            if draft.target != nil { await replaceSession(draft, with: next) }
            else {
                editDraft(draft, next)
                if draft.frameworkDispatch { await draft.resolution?.value; await startSession(draft) }
                else { await launchDraft(draft, terminal: draft.startInTerminal) }
            }
        }
    }
}

private struct StartSessionResult: Decodable { var unit: Unit? }

private struct NewSessionDraft: Codable { var state: CreateState; var text: String; var folderExplicit: Bool }
