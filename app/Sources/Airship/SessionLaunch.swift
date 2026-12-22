import SwiftUI
import AppKit

struct LaneChoice: Equatable {
    var role = ""
    var ref = ""
}

@MainActor @Observable final class ThreadDraft {
    var target: LaunchTarget
    var text = ""
    var requestID = UUID().uuidString
    var attempted: [String]?
    var attachments: [URL] = []
    var busy = false
    var pendingText = ""
    var message = ""
    var failure: Envelope?
    var command: [String] = []
    var lane: LaneChoice?
    var opened: TermTarget?
    var pristine = false
    var inherited: (host: String, cwd: String)?

    init(_ target: LaunchTarget) { self.target = target }

    var hasText: Bool { !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    var editable: Bool { opened == nil && !busy }
    var pendingLabel: String {
        guard let failure else { return message }
        return ["timeout", "operation_outcome_unknown", "start_response"].contains(failure.code ?? "") ? "Start unconfirmed" : "Not sent"
    }

    func attach(_ urls: [URL]) {
        for url in urls where url.isFileURL && !attachments.contains(url) { attachments.append(url) }
    }
}

struct SavedThreadDraft: Codable, Equatable {
    var target: LaunchTarget
    var text: String
    var files: [String]?
    var requestID: String?
    var attempted: [String]?
}

@MainActor extension AirshipStore {
    static let draftKey = "newDraft.v2"

    var projectIndex: ProjectIndex {
        launchCatalog.index(labels: Dictionary(hosts.map { ($0, label($0)) }, uniquingKeysWith: { first, _ in first }))
    }

    func refreshLaunchCatalog(force: Bool = false) {
        guard active else { return }
        let before = launchCatalog.snapshot
        launchCatalog.refresh(runner: cli, inventory: hosts, force: force)
        Task {
            await launchCatalog.settle()
            guard active, launchCatalog.snapshot != before, let draft = pendingSession, draft.opened == nil, !draft.busy else { return }
            let local = inventory.first(where: \.isLocal)?.id
            let snapshot = launchCatalog.snapshot, current = draft.target
            let arrived = draft.attempted == nil && !before.hosts.isEmpty && before.host(current.host) == nil && snapshot.host(current.host) != nil
            if draft.pristine, before.hosts.isEmpty || arrived {
                draft.target = LaunchResolver.initial(snapshot: snapshot, local: local, inherit: draft.inherited, known: hosts)
            } else {
                var next = current
                if arrived, let inherited = draft.inherited, inherited.host == current.host, inherited.cwd.isEmpty, current.cwd == "~" { next.cwd = "" }
                draft.target = LaunchResolver.repair(next, previous: arrived ? nil : current, snapshot: snapshot, local: local, known: hosts)
            }
        }
    }

    func beginNew(host: String? = nil, folder: String? = nil, lane: Bool = false) {
        sheet = nil; paletteOpen = false
        if settingsOpen {
            settingsOpen = false
            if !mock { ShellSettingsWindow.shared.set(open: false, store: self); ShellState.shared.mainWindow?.makeKeyAndOrderFront(nil) }
        }
        refreshLaunchCatalog()
        let local = inventory.first(where: \.isLocal)?.id
        if let draft = pendingSession, draft.opened == nil {
            if !draft.busy, host != nil || folder != nil {
                editDraft(draft) { target in
                    if let host, host != target.host {
                        target.host = host
                        if folder == nil { target.cwd = ""; target.worktree = false }
                    }
                    if let folder { target.cwd = folder; target.worktree = false }
                }
                if let host, folder == nil, launchCatalog.snapshot.host(host) == nil, draft.target.cwd == "~" { draft.inherited = (host, "") }
            }
            if lane, draft.lane == nil { draft.lane = LaneChoice(role: framework.laneRoles.first?.name ?? "") }
            showDraft()
            return
        }
        let saved = savedDraft()
        var inherit: (host: String, cwd: String)?
        if host != nil || folder != nil {
            if folder != nil || host != saved?.target.host { inherit = (host ?? local ?? "local", folder ?? "") }
        } else if saved == nil, let (unitHost, unit) = ShellActions.currentUnit(self), let dir = unit.dir, folderAllowed(dir, host: unitHost) {
            inherit = (unitHost, dir)
        }
        let draft = ThreadDraft(LaunchResolver.initial(snapshot: launchCatalog.snapshot, local: local, inherit: inherit, saved: saved?.target, known: hosts))
        draft.text = saved?.text ?? ""
        draft.attach((saved?.files ?? []).map { URL(fileURLWithPath: $0) })
        if let saved, let requestID = saved.requestID, saved.attempted != nil {
            draft.requestID = requestID; draft.attempted = saved.attempted
        }
        draft.pristine = saved == nil
        draft.inherited = inherit
        if lane { draft.lane = LaneChoice(role: framework.laneRoles.first?.name ?? "") }
        pendingSession = draft
        showDraft()
    }

    private func showDraft() {
        chat.close()
        terminal = nil
        ShellState.shared.selection = nil
        ShellState.shared.terminalAutofocus = true
        NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
    }

    func folderAllowed(_ path: String, host: String) -> Bool {
        let path = ProjectFolderPath.normalized(path)
        return !path.isEmpty && !path.contains("/.airship/worktrees/") && !units.contains {
            $0.0 == host && !$0.1.isFinished && ($0.1.roleName == "lane" || $0.1.owns_worktree == true) && ProjectFolderPath.normalized($0.1.dir ?? "") == path
        }
    }

    func editDraft(_ draft: ThreadDraft, _ mutate: (inout LaunchTarget) -> Void) {
        guard draft.opened == nil, !draft.busy else { return }
        let previous = draft.target
        var next = previous
        mutate(&next)
        draft.pristine = false; draft.inherited = nil
        draft.target = LaunchResolver.repair(next, previous: previous, snapshot: launchCatalog.snapshot, local: inventory.first(where: \.isLocal)?.id, known: hosts)
        if draft.target != previous { draft.failure = nil; draft.pendingText = "" }
        saveNewDraft(draft)
    }

    func savedDraft() -> SavedThreadDraft? {
        guard !mock, let data = sessionPreferences.data(forKey: Self.draftKey) else { return nil }
        return try? JSONDecoder().decode(SavedThreadDraft.self, from: data)
    }

    func saveNewDraft(_ draft: ThreadDraft?) {
        guard !mock, let draft, draft.opened == nil else { return }
        if let data = try? JSONEncoder().encode(SavedThreadDraft(target: draft.target, text: draft.text, files: draft.attachments.isEmpty ? nil : draft.attachments.map(\.path),
                                                                  requestID: draft.attempted == nil ? nil : draft.requestID, attempted: draft.attempted)) {
            sessionPreferences.set(data, forKey: Self.draftKey)
        }
    }

    var launchBusy: Bool { pendingSession?.busy == true }

    private func launchAccepts(_ host: String) -> [String]? {
        launchCatalog.snapshot.host(host)?.accepts ?? inventory.first(where: { $0.id == host })?.accepts ?? frames[host]?.capacity?.accepts
    }

    func launchRole(_ host: String) -> String { LaunchResolver.role(accepts: launchAccepts(host)) }

    func threadBlock(_ host: String) -> String? {
        LaunchResolver.accepts(launchAccepts(host)) ? nil : "This machine does not accept threads"
    }

    func launchDraft(_ draft: ThreadDraft, terminal: Bool = false, prompt override: String? = nil) async {
        await beginLaunch(draft, terminal: terminal, prompt: override)?.value
    }

    @discardableResult func beginLaunch(_ draft: ThreadDraft, terminal: Bool = false, prompt override: String? = nil) -> Task<Void, Never>? {
        let text = draft.text
        guard draft.opened == nil, !draft.busy, terminal || override != nil || draft.hasText, canMutate(draft.target.host) else { return nil }
        if let blocked = threadBlock(draft.target.host) {
            draft.command = ["host", "ls"]
            draft.failure = .local("not_accepting", blocked, hint: "Choose another machine, or let this one accept orchestrators or agents.")
            return nil
        }
        let staged = draft.attachments
        let prompt = override ?? (terminal || !staged.isEmpty || text.hasPrefix("/") ? "" : text)
        let multiple = LaunchResolver.multipleAccounts(launchCatalog.snapshot, host: draft.target.host, runtime: draft.target.runtime)
        let role = launchRole(draft.target.host)
        draft.busy = true; draft.failure = nil; draft.pendingText = prompt
        draft.message = "Starting " + RuntimeName.label(draft.target.runtime) + " on " + label(draft.target.host) + "…"
        let payload = draft.target.argv(role: role, requestID: nil, prompt: prompt, multipleAccounts: multiple)
        let intent = LaunchRequest.intent(payload, text: text, files: staged.map(\.path), terminal: terminal)
        draft.requestID = LaunchRequest.id(draft.requestID, attempted: draft.attempted, next: intent); draft.attempted = intent
        saveNewDraft(draft)
        return Task {
            await finishLaunch(draft, role: role, text: text, prompt: prompt, staged: staged, multiple: multiple, terminal: terminal)
        }
    }

    private func finishLaunch(_ draft: ThreadDraft, role: String, text: String, prompt: String, staged: [URL], multiple: Bool, terminal: Bool) async {
        var args = draft.target.argv(role: role, requestID: draft.requestID, prompt: prompt, multipleAccounts: multiple)
        var result = await cli.run(args, host: nil, timeout: nil)
        if !result.succeeded, Self.rejects(result, option: "--request-id") {
            args = draft.target.argv(role: role, requestID: nil, prompt: prompt, multipleAccounts: multiple)
            result = await cli.run(args, host: nil, timeout: nil)
        }
        draft.command = args
        refresh()
        draft.busy = false; draft.message = ""
        guard result.succeeded else {
            draft.failure = result
            if pendingSession === draft { saveNewDraft(draft) } else { show(result, args: args) }
            return
        }
        acceptStart(result, draft: draft, text: prompt.isEmpty ? text : "", staged: staged, terminal: terminal)
    }

    static func rejects(_ result: Envelope, option: String) -> Bool {
        guard ["usage", "invalid_value", "unknown_option", "invalid_request"].contains(result.code ?? "") || result.error?.kind == "usage" else { return false }
        return (result.error?.message ?? "").contains(option) || (result.error?.hint ?? "").contains(option)
    }

    private func acceptStart(_ result: Envelope, draft: ThreadDraft, text: String, staged: [URL], terminal: Bool) {
        guard let unit = result.data(as: StartSessionResult.self)?.unit,
              let name = unit.name ?? unit.id?.split(separator: ":").last.map(String.init) else {
            draft.failure = .local("start_response", "Started, but the session address was missing", hint: "Retry is safe: it returns the session that already started.")
            return
        }
        let parts = unit.id?.split(separator: ":") ?? []
        let host = unit.host ?? (parts.count == 2 ? String(parts[0]) : draft.target.host)
        let target = TermTarget(host: host, target: name, title: name)
        let prompt = draft.pendingText
        draft.opened = target; draft.pendingText = ""
        if let open = pendingSession, open !== draft, !open.busy, open.requestID == draft.requestID {
            open.requestID = UUID().uuidString; open.attempted = nil
        }
        launchCatalog.remember(draft.target, persist: !mock)
        if !mock { sessionPreferences.removeObject(forKey: Self.draftKey) }
        if frames[host] == nil { frames[host] = HostStatus(id: host) }
        if frames[host]?.units?.contains(where: { $0.displayName == name }) != true {
            if frames[host]?.units == nil { frames[host]?.units = [] }
            frames[host]?.units?.append(unit)
        }
        if !text.isEmpty { chat.keepFirstDraft(text, target: target, store: self, unit: unit) }
        let showing = active && pendingSession === draft
        if terminal { terminalModes[target.id] = true }
        if showing {
            ShellState.shared.terminalAutofocus = true
            ShellState.shared.selection = .unit(host: host, name: name)
            if !terminal, !text.isEmpty || !staged.isEmpty { terminalModes[target.id] = false }
            openTerminal(host, name, unit: unit)
            if !prompt.isEmpty, !terminal, unitForDisplay(target)?.conversationBinding == unit.conversationBinding {
                chat.history.beginLaunch(prompt, binding: unit.conversationBinding)
            }
            NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
        }
        if !staged.isEmpty { deliverStaged(staged, to: target, unit: unit, showing: showing, terminal: terminal) }
        launchCatalog.invalidate()
    }

    private func deliverStaged(_ staged: [URL], to target: TermTarget, unit: Unit, showing: Bool, terminal: Bool) {
        if showing, acceptsFileDrop(target) { dropFiles(DroppedFiles(urls: staged), on: target, mounting: true); return }
        guard !mock else { return }
        if !terminal { terminalModes[target.id] = false }
        chat.attachFiles(staged, target: target, store: self, scope: unit.unit_id.map { target.host + "|unit:" + $0 })
        setToast(Toast(message: StagedFiles.kept(staged.count, on: target.title), hint: StagedFiles.hint(terminal: terminal), error: false))
    }

    func showModelPicker(_ host: String, _ unit: Unit) {
        openTerminal(host, unit.displayName, unit: unit)
        Task {
            try? await Task.sleep(for: .milliseconds(300))
            NotificationCenter.default.post(name: .airshipSessionChip, object: ComposerChipKey.model.rawValue)
        }
    }

    func startLane(_ draft: ThreadDraft) async {
        guard let lane = draft.lane, !lane.role.isEmpty, draft.opened == nil, !draft.busy, canMutate(draft.target.host) else { return }
        var args = ["lane", lane.role]
        let ref = lane.ref.trimmingCharacters(in: .whitespacesAndNewlines)
        if !ref.isEmpty { args.append(ref) }
        args += ["--host", draft.target.host]
        if !draft.target.runtime.isEmpty { args += ["--runtime", draft.target.runtime] }
        if !draft.target.model.isEmpty { args += ["--model", draft.target.model] }
        if !draft.target.effort.isEmpty { args += ["--effort", draft.target.effort] }
        draft.busy = true; draft.failure = nil; draft.message = "Starting lane…"
        let result = await cli.run(args, host: nil, timeout: 120)
        draft.command = args
        refresh()
        draft.busy = false; draft.message = ""
        guard result.succeeded else { draft.failure = result; return }
        draft.lane = nil
        acceptStart(result, draft: draft, text: draft.text, staged: [], terminal: false)
    }
}

private struct StartSessionResult: Decodable { var unit: Unit? }
