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
        a += ["--cwd", cwd.isEmpty ? "~" : cwd]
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
    var launchedUnit: Unit?
    var text = ""
    var pendingText = ""
    var startInTerminal = false
    var resolving = false
    var resolutionFailed = false
    var resolveGeneration = 0
    var resolution: Task<Void, Never>?
    var metadata: Task<Void, Never>?
    var inspection: Task<Envelope, Never>?
    var folderExplicit = false
    var folderChoices: [String: String] = [:]
    var projects: [ProjectFolder] = []
    var startUncertain = false
    var rosterHost: String?
    var rosterLoadedAt: Date?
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
    var editable: Bool { !submitted && !busy && !startUncertain }
    func markSubmitted() {
        guard !submitted else { return }
        submitted = true; expanded = false
    }
}

@MainActor extension AirshipStore {
    func beginNew(_ kind: String = "orchestrator", host: String? = nil, folder: String? = nil) {
        guard !launchBusy else { return }
        if let target = terminal { cancelDraftReads(sessions[target.id]) }
        sheet = nil; paletteOpen = false
        if settingsOpen {
            settingsOpen = false
            if !mock { ShellSettingsWindow.shared.set(open: false, store: self); ShellState.shared.mainWindow?.makeKeyAndOrderFront(nil) }
        }
        if let draft = pendingSession, draft.target == nil {
            var next = draft.state
            if next.kind != kind { next.kind = kind; next.host = defaultDraftHost(kind) }
            if let host { next.host = host }
            editDraft(draft, next, folderChoice: folder)
            chat.close()
            terminal = nil
            ShellState.shared.selection = nil
            ShellState.shared.terminalAutofocus = true
            NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
            return
        }
        let chosen = host ?? defaultDraftHost(kind)
        let selected = ShellActions.currentUnit(self).flatMap { $0.0 == chosen && folderAllowed($0.1.dir ?? "", host: chosen) ? $0.1.dir : nil }
        let draft = SessionLaunch(CreateState(kind: kind, host: chosen, cwd: folder ?? selected ?? ""))
        if !mock, let data = sessionPreferences.data(forKey: "newDraft.v1"),
           let saved = try? JSONDecoder().decode(NewSessionDraft.self, from: data),
           saved.unresolvedStart != nil || host == nil && folder == nil {
            draft.state = saved.state; draft.text = saved.text
            draft.folderExplicit = saved.folderExplicit
            draft.folderChoices = saved.folderChoices ?? [:]
            if saved.folderExplicit { draft.folderChoices[saved.state.host] = saved.state.cwd }
            if let failure = saved.unresolvedStart {
                draft.startUncertain = true; draft.failure = failure; draft.command = saved.startCommand ?? []
            } else {
                draft.state.kind = kind
                if saved.state.kind != kind {
                    draft.state.host = chosen; draft.state.runtime = ""; draft.state.model = ModelSelection()
                    if !saved.folderExplicit { draft.state.cwd = "" }
                }
                if !hosts.contains(draft.state.host) && draft.state.host != chosen {
                    draft.state.host = chosen; draft.state.runtime = ""; draft.state.model = ModelSelection()
                }
                if draft.state.host != saved.state.host {
                    draft.state.cwd = draft.folderChoices[draft.state.host] ?? ""
                    draft.folderExplicit = draft.folderChoices[draft.state.host] != nil
                }
                if !draft.folderExplicit && !folderAllowed(draft.state.cwd, host: draft.state.host) { draft.state.cwd = "" }
            }
        }
        if !draft.startUncertain { draft.folderExplicit = folder != nil || draft.folderExplicit }
        pendingSession = draft
        chat.close()
        terminal = nil
        ShellState.shared.selection = nil
        ShellState.shared.terminalAutofocus = true
        if kind == "lane", !draft.startUncertain { draft.state.role = framework.laneRoles.first?.name ?? ""; draft.laneOpen = true }
        if !draft.startUncertain { scheduleDraftResolution(draft) }
    }

    func defaultDraftHost(_ kind: String) -> String {
        if let saved = sessionPreferences.string(forKey: "newHost." + kind), hosts.contains(saved) { return saved }
        return inventory.first(where: \.isLocal)?.id ?? "local"
    }

    func folderAllowed(_ path: String, host: String) -> Bool {
        func normalized(_ value: String) -> String { ProjectFolderPath.normalized(value) }
        let path = normalized(path)
        return !path.isEmpty && !path.contains("/.airship/worktrees/") && !units.contains {
            $0.0 == host && !$0.1.isFinished && ($0.1.roleName == "lane" || $0.1.owns_worktree == true) && normalized($0.1.dir ?? "") == path
        }
    }

    func saveNewDraft(_ draft: SessionLaunch?) {
        guard !mock, let draft, draft.target == nil else { return }
        if let data = try? JSONEncoder().encode(NewSessionDraft(state: draft.state, text: draft.text, folderExplicit: draft.folderExplicit, folderChoices: draft.folderChoices, unresolvedStart: draft.startUncertain ? draft.failure : nil, startCommand: draft.startUncertain ? draft.command : nil)) {
            sessionPreferences.set(data, forKey: "newDraft.v1")
        }
    }

    func scheduleDraftResolution(_ draft: SessionLaunch) {
        draft.resolveGeneration += 1
        draft.resolution?.cancel()
        draft.metadata?.cancel()
        let generation = draft.resolveGeneration
        draft.resolution = Task { await resolveDraft(draft, generation: generation) }
    }

    func editDraft(_ draft: SessionLaunch, _ next: CreateState, folderChoice: String? = nil) {
        guard draft.target == nil, draft.editable else { return }
        let old = draft.state
        var next = next
        if draft.folderExplicit { draft.folderChoices[old.host] = old.cwd }
        if old.host != next.host {
            next.cwd = draft.folderChoices[next.host] ?? ""
            draft.folderExplicit = draft.folderChoices[next.host] != nil
            draft.projects = []
        }
        if old.host != next.host || old.kind != next.kind {
            next.runtime = ""; next.model = ModelSelection()
            if !draft.folderExplicit { next.cwd = "" }
        } else if old.cwd != next.cwd { draft.folderExplicit = true }
        if let folderChoice { next.cwd = folderChoice; draft.folderExplicit = true }
        if draft.folderExplicit { draft.folderChoices[next.host] = next.cwd }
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
        guard draft.resolveGeneration == generation, draft.target == nil, !Task.isCancelled else { return }
        let host = draft.state.host, kind = draft.state.kind
        var state = draft.state
        let needsRuntime = state.runtime.isEmpty
        draft.resolving = true; draft.resolutionFailed = false; draft.failure = nil
        defer { if draft.resolveGeneration == generation { draft.resolving = false } }
        draft.record("config.begin")
        let config = await cli.run(["config", "get"], host: nil, timeout: 8)
        draft.record("config.end")
        guard active, !Task.isCancelled, draft.resolveGeneration == generation, draft.target == nil else { return }
        if !config.succeeded { draft.command = ["config", "get"]; draft.failure = config; draft.resolutionFailed = true; return }
        let cfg = config.data?["config"]
        let repos = cfg?["hosts"]?[host]?["repos"]?.object ?? [:]
        var projectPaths = Set<String>()
        draft.projects = repos.keys.sorted().compactMap { name in
            guard let path = repos[name]?.string, folderAllowed(path, host: host), projectPaths.insert(path).inserted else { return nil }
            return ProjectFolder(name: name, path: path, repository: true)
        }
        if state.runtime.isEmpty {
            state.runtime = sessionPreferences.string(forKey: "newRuntime." + host)
                ?? cfg?["defaults"]?[kind + "_runtime"]?.string ?? ""
        }
        if needsRuntime, state.model == ModelSelection(), let saved = sessionPreferences.data(forKey: "newModel." + host + "." + state.runtime),
           let model = try? JSONDecoder().decode(ModelSelection.self, from: saved) { state.model = model }
        if state.cwd.isEmpty {
            state.cwd = (repos.keys.sorted().compactMap { repos[$0]?.string } + RecentFolders.list(host: host, defaults: sessionPreferences))
                .first(where: { folderAllowed($0, host: host) }) ?? "~"
        }
        draft.state.runtime = state.runtime; draft.state.cwd = state.cwd; draft.state.model = state.model
        saveNewDraft(draft)
        draft.metadata = Task {
            draft.record("roster.begin")
            let pair = await draftRoster(draft, host: host)
            guard active, !Task.isCancelled, draft.resolveGeneration == generation, draft.state.host == host else { return }
            draft.record("roster.end")
            if pair.2 == nil {
                draft.roster = pair.0; draft.defaults = pair.1
                draft.rosterHost = host; draft.rosterLoadedAt = Date()
            }
        }
    }

    func launchDraft(_ draft: SessionLaunch, terminal: Bool = false) async {
        guard draft.target == nil, draft.editable, !launchQueued,
              terminal || !draft.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        guard !mock, canMutate(draft.state.host) else { return }
        launchQueued = true
        defer { if draft.target == nil { launchQueued = false } }
        // Freeze the chosen values while awaiting the read-only resolver.
        draft.busy = true
        await draft.resolution?.value
        draft.busy = false
        guard active, !Task.isCancelled, pendingSession === draft, !draft.resolutionFailed, draft.editable, canMutate(draft.state.host) else { saveNewDraft(draft); return }
        let text = draft.text
        draft.startInTerminal = terminal
        draft.pendingText = terminal ? "" : text
        draft.laneOpen = false
        // ASSUMED(First Send creates a plain session for every kind; Start lane retains framework dispatch.)
        await startSession(draft, plainSession: true)
        guard let target = draft.target else {
            draft.pendingText = ""; draft.laneOpen = draft.state.kind == "lane"; saveNewDraft(draft); return
        }
        launchQueued = false
        chat.keepFirstDraft(draft.text, target: target, store: self, unit: draft.launchedUnit)
        draft.text = ""
        if !active || terminal || text.hasPrefix("/") {
            draft.pendingText = ""
            return
        }
        await chat.sendFirst(target, text: text, store: self, unit: draft.launchedUnit)
    }

    var launchBusy: Bool { launchQueued || pendingSession?.busy == true || sessions.values.contains { $0.busy } }

    func cancelDraftReads(_ draft: SessionLaunch?) {
        guard let draft else { return }
        draft.resolveGeneration += 1
        draft.resolution?.cancel(); draft.resolution = nil
        draft.metadata?.cancel(); draft.metadata = nil
        draft.inspection?.cancel(); draft.inspection = nil
        draft.resolving = false
    }

    func startSession(_ draft: SessionLaunch, resolve: Bool = false, plainSession: Bool = false) async {
        guard !draft.busy, !draft.submitted, !draft.startUncertain, canMutate(draft.state.host), resolve || !draft.resolutionFailed else { return }
        // Preview controls may change synthetic state but can never start or stop a unit.
        guard !mock else { return }
        draft.busy = true; draft.failure = nil; draft.message = "Starting…"
        defer { draft.busy = false }
        if resolve {
            await resolveDraft(draft)
            guard draft.failure == nil else { draft.message = ""; return }
        }
        guard canMutate(draft.state.host) else { draft.message = ""; return }
        draft.message = "Starting " + RuntimeName.label(draft.state.runtime) + " on " + label(draft.state.host) + "…"
        draft.frameworkDispatch = draft.state.kind == "lane" && !plainSession
        draft.command = draft.state.argv(plainSession: plainSession)
        draft.record("start.begin")
        draft.startUncertain = true
        draft.failure = .local("operation_outcome_unknown", "Session start is awaiting confirmation", hint: "Inspect host operations before starting another session.")
        saveNewDraft(draft)
        let result = await cli.run(draft.command, host: nil, timeout: 30)
        draft.record("start.end")
        refresh()
        guard result.succeeded else {
            draft.failure = result; draft.message = ""
            draft.startUncertain = result.code == "operation_outcome_unknown" || result.error?.details?["operation_id"]?.string != nil
            saveNewDraft(draft)
            return
        }
        acceptStart(result, draft: draft, plainSession: plainSession)
    }

    private func acceptStart(_ result: Envelope, draft: SessionLaunch, plainSession: Bool) {
        draft.failure = nil; draft.startUncertain = false
        guard let unit = result.data?["unit"], let decoded = result.data(as: StartSessionResult.self)?.unit,
              let host = decoded.host ?? (unit["id"]?.string?.split(separator: ":").count == 2 ? unit["id"]?.string?.split(separator: ":").first.map(String.init) : nil),
              let name = decoded.name ?? decoded.id?.split(separator: ":").last.map(String.init) else {
            // A successful start with an unreadable response must never be retried blindly.
            draft.submitted = true
            draft.failure = .local("start_response", "Started, but the session address was missing", hint: "Refresh the sidebar and open the new session there.")
            draft.startUncertain = true; saveNewDraft(draft)
            draft.message = ""; return
        }
        draft.retryState = nil
        draft.resolvedModel = ModelSelection(model: decoded.model ?? "", effort: decoded.effort ?? "", context: decoded.ctx_limit.map(String.init) ?? "", provider: decoded.provider ?? "")
        draft.state.name = name; draft.state.host = host
        draft.state.runtime = decoded.runtime ?? (draft.state.kind == "lane" ? "" : draft.state.runtime)
        draft.state.cwd = decoded.dir ?? draft.state.cwd
        let target = TermTarget(host: host, target: name, title: name)
        draft.launchedUnit = decoded
        chat.keepFirstDraft(draft.text, target: target, store: self, unit: decoded)
        if pendingSession == nil || pendingSession === draft { sessionPreferences.removeObject(forKey: "newDraft.v1") }
        draft.target = target
        let selected = unitForDisplay(target)
        let sameOwner = terminal?.id == target.id && TerminalAttachment.processIdentity(selected) == TerminalAttachment.processIdentity(decoded)
        let shouldOpen = active && (pendingSession === draft || sameOwner)
        retainSession(draft, target: target, unit: decoded)
        if sameOwner { sessions[target.id] = draft }
        if frames[host] == nil { frames[host] = HostStatus(id: host) }
        if frames[host]?.units?.contains(where: { $0.displayName == name }) != true {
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
        openTerminal(host, name, unit: sameOwner ? selected : decoded)
        draft.record("chat.open")
        NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
    }

    func sessionRoster(_ host: String) async -> (ModelsList, ModelsDefaults) {
        await roster(host)
    }

    func inspectStart(_ draft: SessionLaunch) async {
        guard draft.startUncertain, !draft.busy else { return }
        draft.busy = true; draft.message = "Checking original start…"
        defer { draft.busy = false; draft.message = ""; draft.inspection = nil }
        guard let operation = draft.failure?.error?.details?["operation_id"]?.string else {
            let task = Task { await cli.run(["operation", "ls", "--state", "all"], host: draft.state.host) }
            draft.inspection = task
            let result = await task.value
            guard active, !task.isCancelled else { return }
            draft.failure?.error?.hint = result.succeeded ? "Inspect the host operations and open the original session from the sidebar. No new start was requested." : result.error?.message
            saveNewDraft(draft); return
        }
        let task = Task { await cli.run(["operation", "show", operation], host: draft.state.host) }
        draft.inspection = task
        let result = await task.value
        guard active, !task.isCancelled, !Task.isCancelled else { return }
        guard result.succeeded, let record = result.data?["operation"], record["id"]?.string == operation,
              record["command"]?.string == "start" else {
            draft.failure?.error?.hint = result.succeeded ? "The original start is still unconfirmed. Inspect its operation before creating another session." : result.error?.message
            saveNewDraft(draft); return
        }
        if ["failed", "cancelled"].contains(record["phase"]?.string ?? ""), record["outcome"]?.string == "not_attempted" {
            draft.startUncertain = false; draft.failure = nil; draft.submitted = false; draft.pendingText = ""
            saveNewDraft(draft); return
        }
        guard record["phase"]?.string == "succeeded", let data = record["result"] else {
            draft.failure?.error?.hint = "The original start is still unconfirmed. Inspect its operation before creating another session."
            saveNewDraft(draft); return
        }
        acceptStart(.success(data), draft: draft, plainSession: !draft.frameworkDispatch)
        if let target = draft.target {
            chat.keepFirstDraft(draft.text, target: target, store: self)
            draft.text = ""; draft.pendingText = ""
        }
    }

    private func draftRoster(_ draft: SessionLaunch, host: String) async -> (ModelsList, ModelsDefaults, Envelope?, [String]) {
        if draft.rosterHost == host, let at = draft.rosterLoadedAt, Date().timeIntervalSince(at) < 60 {
            return (draft.roster, draft.defaults, nil, [])
        }
        let modelArgs = ["models", "ls", "--all"], defaultArgs = ["models", "defaults"]
        async let modelRead = cli.run(modelArgs, host: host)
        async let defaultRead = cli.run(defaultArgs, host: host)
        let (models, defaults) = await (modelRead, defaultRead)
        if !models.succeeded { return (ModelsList(), ModelsDefaults(), models, CLIArgs.full(modelArgs, host: host)) }
        if !defaults.succeeded { return (ModelsList(), ModelsDefaults(), defaults, CLIArgs.full(defaultArgs, host: host)) }
        return (models.data(as: ModelsList.self) ?? ModelsList(), defaults.data(as: ModelsDefaults.self) ?? ModelsDefaults(), nil, [])
    }

    func replaceSession(_ draft: SessionLaunch, with next: CreateState) async {
        guard draft.editable, !mock, canMutate(next.host), canMutate(draft.target?.host ?? draft.state.host) else { return }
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
            guard canMutate(target.host), canMutate(next.host) else {
                draft.message = ""; draft.busy = false; draft.retryState = next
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
        guard !draft.startUncertain, canMutate(host ?? draft.retryState?.host ?? draft.state.host),
              draft.target.map({ canMutate($0.host) }) != false else { return }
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

private struct NewSessionDraft: Codable { var state: CreateState; var text: String; var folderExplicit: Bool; var folderChoices: [String: String]?; var unresolvedStart: Envelope?; var startCommand: [String]? }
