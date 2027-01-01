import SwiftUI
import AppKit

struct LaneChoice: Equatable {
    var role = ""
    var ref = ""
}

struct LaneRequest: Equatable {
    var host: String
    var args: [String]
}

@MainActor @Observable final class ThreadDraft {
    @ObservationIgnored private(set) var owner = UUID()
    @ObservationIgnored private(set) var submittedOwner: UUID?
    @ObservationIgnored var onEdit: ((ThreadDraft) -> Void)?
    var target: LaunchTarget
    var text = "" { didSet { edited() } }
    var requestID = UUID().uuidString
    var attempt: LaunchAttempt?
    var requested: (terminal: Bool, prompt: String?) = (false, nil)
    var attachments: [URL] = [] { didSet { edited() } }
    var preparingAttachments = false
    var attachmentIssue: AttachmentIssue?
    var busy = false
    var pendingText = ""
    var message = ""
    var failure: Envelope?
    var command: [String] = []
    var lane: LaneChoice?
    var requestedLane: LaneRequest?
    var opened: TermTarget?
    var pristine = false
    var inherited: (host: String, cwd: String)?

    init(_ target: LaunchTarget) { self.target = target }

    var hasText: Bool { !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    var editable: Bool { opened == nil && !busy }
    var keepsSentTarget: Bool { attempt?.target == target }
    var unconfirmed: Bool { ["timeout", "operation_outcome_unknown", "start_response"].contains(failure?.code ?? "") }
    var pendingLabel: String {
        guard failure != nil else { return message }
        return unconfirmed ? "Start unconfirmed" : "Not sent"
    }

    private func edited() {
        if busy { owner = UUID() }
        onEdit?(self)
    }

    func starting() {
        submittedOwner = owner
        busy = true
        failure = nil
        attachmentIssue = nil
    }

    func attach(_ urls: [URL]) {
        for url in urls where url.isFileURL && !attachments.contains(url) { attachments.append(url) }
    }
}

@MainActor extension AirshipStore {
    nonisolated static let draftKey = "newDraft.v2"

    var projectIndex: ProjectIndex {
        launchCatalog.index(labels: Dictionary(hosts.map { ($0, label($0)) }, uniquingKeysWith: { first, _ in first }))
    }

    func refreshLaunchCatalog(force: Bool = false) {
        guard active else { return }
        let before = launchCatalog.snapshot
        let pickerHosts = inventoryLive ? inventory.compactMap(\.id) : hosts
        launchCatalog.refresh(runner: cli, inventory: pickerHosts, inventoryIsCurrent: inventoryLive, force: force)
        Task {
            await launchCatalog.settle()
            guard active, launchCatalog.snapshot != before, let draft = pendingSession, draft.opened == nil, !draft.busy, !draft.keepsSentTarget else { return }
            let local = inventory.first(where: \.isLocal)?.id
            let snapshot = launchCatalog.snapshot, current = draft.target
            let arrived = !before.hosts.isEmpty && before.host(current.host) == nil && snapshot.host(current.host) != nil
            if draft.pristine, before.hosts.isEmpty || arrived {
                draft.target = LaunchResolver.initial(snapshot: snapshot, local: local, inherit: draft.inherited, known: hosts)
            } else {
                var next = current
                if arrived, let inherited = draft.inherited, inherited.host == current.host, inherited.cwd.isEmpty, current.cwd == "~" { next.cwd = "" }
                draft.target = LaunchResolver.repair(next, previous: arrived ? nil : current, snapshot: snapshot, local: local, known: keeping(current.host))
            }
        }
    }

    private func keeping(_ host: String) -> [String] { host == "local" ? hosts : hosts + [host] }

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
                if let host, folder == nil, launchCatalog.snapshot.host(host) == nil, draft.target.cwd == "~" { draft.inherited = (host, ""); saveNewDraft(draft) }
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
        var restored = saved?.target, awaiting: (host: String, cwd: String)?
        if inherit == nil, saved?.awaitsFolder == true, let host = restored?.host {
            if launchCatalog.snapshot.host(host) == nil { awaiting = (host, "") } else { restored?.cwd = "" }
        }
        let draft: ThreadDraft
        if let saved, saved.attempt?.target == saved.target, inherit.map({ $0.host == saved.target.host && ($0.cwd.isEmpty || $0.cwd == saved.target.cwd) }) ?? true {
            draft = ThreadDraft(saved.target)
        } else {
            draft = ThreadDraft(LaunchResolver.initial(snapshot: launchCatalog.snapshot, local: local, inherit: inherit, saved: restored, known: restored.map { keeping($0.host) } ?? hosts))
        }
        draft.text = saved?.text ?? ""
        draft.attach((saved?.files ?? []).map { URL(fileURLWithPath: $0) })
        if let saved, let requestID = saved.requestID, saved.attempt != nil {
            draft.requestID = requestID; draft.attempt = saved.attempt
        }
        draft.pristine = saved == nil
        draft.inherited = inherit ?? awaiting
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
        if next == previous, draft.keepsSentTarget { return }
        draft.pristine = false
        if next.host != previous.host || next.cwd != previous.cwd { draft.inherited = nil }
        draft.target = LaunchResolver.repair(next, previous: previous, snapshot: launchCatalog.snapshot, local: inventory.first(where: \.isLocal)?.id, known: keeping(next.host))
        if draft.target != previous { draft.failure = nil; draft.pendingText = "" }
        saveNewDraft(draft)
    }

    func removeAttachment(_ url: URL, from draft: ThreadDraft) {
        guard !mock, draft.editable, draft.attachments.contains(url) else { return }
        draft.attachments.removeAll { $0 == url }
        draft.attachmentIssue = nil
        saveNewDraft(draft)
        chat.drafts.removeCopies([url.path])
    }

    func shareDraftOwners() {
        chat.drafts.otherOwners = { [weak self] in self?.newThreadFiles ?? [] }
    }

    var newThreadFiles: Set<String> {
        var paths = Set(launchFiles.values.joined()).union(savedDraft()?.files ?? [])
        if let draft = pendingSession, draft.opened == nil { paths.formUnion(draft.attachments.map(\.path)) }
        return paths
    }

    func switchNewDraft(to next: ThreadDraft?) {
        guard pendingSession !== next else { return }
        saveNewDraft(pendingSession)
        pendingSession?.onEdit = nil
        next?.onEdit = { [weak self] draft in self?.saveNewDraft(draft, debounce: true) }
    }

    func savedDraft() -> SavedThreadDraft? { mock ? nil : newDrafts.load() }

    func saveNewDraft(_ draft: ThreadDraft?, debounce: Bool = false) {
        guard !mock, let draft, pendingSession === draft, draft.opened == nil else { return }
        let awaitsFolder = draft.target.cwd == "~" && launchCatalog.snapshot.host(draft.target.host) == nil && draft.inherited.map { $0.host == draft.target.host && $0.cwd.isEmpty } == true
        let saved = SavedThreadDraft(owner: draft.owner, target: draft.target, text: draft.text, files: draft.attachments.isEmpty ? nil : draft.attachments.map(\.path),
                                     requestID: draft.attempt == nil ? nil : draft.requestID, attempt: draft.attempt, awaitsFolder: awaitsFolder ? true : nil)
        if debounce { newDrafts.schedule(saved) } else { newDrafts.flush(saved) }
    }

    var launchBusy: Bool { pendingSession?.busy == true }

    private func launchAccepts(_ host: String) -> [String]? {
        launchCatalog.snapshot.host(host)?.accepts ?? inventory.first(where: { $0.id == host })?.accepts ?? frames[host]?.capacity?.accepts
    }

    func launchRole(_ host: String) -> String { LaunchResolver.role(accepts: launchAccepts(host)) }

    func machineRemoved(_ host: String) -> Bool { !inventory.isEmpty && host != "local" && !hosts.contains(host) }

    func threadBlock(_ host: String) -> String? {
        if machineRemoved(host) { return "This machine was removed" }
        return LaunchResolver.accepts(launchAccepts(host)) ? nil : "This machine does not accept threads"
    }

    func launchDraft(_ draft: ThreadDraft, terminal: Bool = false, prompt override: String? = nil) async {
        await beginLaunch(draft, terminal: terminal, prompt: override)?.value
    }

    func canRetry(_ draft: ThreadDraft) -> Bool {
        if let lane = draft.requestedLane { return draft.opened == nil && !draft.busy && canMutate(lane.host) && !machineRemoved(lane.host) }
        return !draft.busy && (draft.hasText || draft.requested.terminal || draft.requested.prompt != nil) && canMutate(draft.target.host) && threadBlock(draft.target.host) == nil
    }

    @discardableResult func retryLaunch(_ draft: ThreadDraft) -> Task<Void, Never>? {
        guard canRetry(draft) else { return nil }
        if let lane = draft.requestedLane { return beginLane(draft, lane) }
        return beginLaunch(draft, terminal: draft.requested.terminal, prompt: draft.requested.prompt)
    }

    @discardableResult func beginLaunch(_ draft: ThreadDraft, terminal: Bool = false, prompt override: String? = nil) -> Task<Void, Never>? {
        let text = draft.text
        guard draft.opened == nil, !draft.busy, !draft.preparingAttachments, terminal || override != nil || draft.hasText else { return nil }
        if let blocked = threadBlock(draft.target.host) {
            guard !draft.unconfirmed else { return nil }
            draft.requested = (terminal, override); draft.requestedLane = nil
            draft.command = ["host", "ls"]
            draft.failure = machineRemoved(draft.target.host) ? .local("host_removed", blocked, hint: "Choose another machine. The draft is kept.")
                : .local("not_accepting", blocked, hint: "Choose another machine, or let this one accept orchestrators or agents.")
            return nil
        }
        guard canMutate(draft.target.host) else { return nil }
        let staged = draft.attachments, files = staged.map(\.path)
        let unedited = draft.attempt.flatMap { $0.target == draft.target && $0.text == text && $0.files == files ? $0 : nil }
        let terminal = terminal || (override == nil && unedited?.terminal == true)
        draft.requested = (terminal, override); draft.requestedLane = nil
        let sent = unedited.flatMap { $0.terminal == terminal && $0.prompt == override ? $0 : nil }
        let prompt = override ?? (terminal || !staged.isEmpty || text.hasPrefix("/") ? "" : text)
        let multiple = sent?.multipleAccounts ?? LaunchResolver.multipleAccounts(launchCatalog.snapshot, host: draft.target.host, runtime: draft.target.runtime)
        let role = sent?.role ?? launchRole(draft.target.host)
        let holder = draft.owner
        if !files.isEmpty { launchFiles[holder] = files }
        draft.starting(); draft.pendingText = prompt
        draft.message = "Starting " + RuntimeName.label(draft.target.runtime) + " on " + label(draft.target.host) + "…"
        if draft.attempt != nil, sent == nil { draft.requestID = UUID().uuidString }
        draft.attempt = sent ?? LaunchAttempt(target: draft.target, text: text, files: files, terminal: terminal, prompt: override, role: role, multipleAccounts: multiple)
        saveNewDraft(draft)
        return Task {
            await finishLaunch(draft, role: role, text: text, prompt: prompt, staged: staged, multiple: multiple, terminal: terminal)
            guard draft.opened == nil else { return }
            launchFiles[holder] = nil
            chat.drafts.removeCopies(files)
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
        await acceptStart(result, draft: draft, text: prompt.isEmpty ? text : "", staged: staged, terminal: terminal)
    }

    static func rejects(_ result: Envelope, option: String) -> Bool {
        guard ["usage", "invalid_value", "unknown_option", "invalid_request"].contains(result.code ?? "") || result.error?.kind == "usage" else { return false }
        return (result.error?.message ?? "").contains(option) || (result.error?.hint ?? "").contains(option)
    }

    private func acceptStart(_ result: Envelope, draft: ThreadDraft, text: String, staged: [URL], terminal: Bool) async {
        guard let unit = result.data(as: StartSessionResult.self)?.unit,
              let name = unit.name ?? unit.id?.split(separator: ":").last.map(String.init) else {
            draft.failure = .local("start_response", "Started, but the session address was missing", hint: draft.requestedLane == nil ? "Retry is safe: it returns the session that already started." : "Look for the lane in the sidebar. Retry starts another one.")
            return
        }
        let parts = unit.id?.split(separator: ":") ?? []
        let host = unit.host ?? (parts.count == 2 ? String(parts[0]) : draft.target.host)
        let target = TermTarget(host: host, target: name, title: name)
        let prompt = draft.pendingText
        if let open = pendingSession, open.owner != draft.submittedOwner {
            if !open.busy, open.requestID == draft.requestID {
                open.requestID = UUID().uuidString; open.attempt = nil
            }
            saveNewDraft(open)
        } else if !mock, let owner = draft.submittedOwner {
            newDrafts.finish(owner: owner, requestID: draft.requestID)
        }
        draft.opened = target; draft.pendingText = ""
        launchCatalog.remember(draft.target, persist: !mock)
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
        launchCatalog.invalidate()
        if !staged.isEmpty { await deliverStaged(staged, to: target, unit: unit, showing: showing, terminal: terminal, holder: draft.submittedOwner) }
    }

    private func deliverStaged(_ staged: [URL], to target: TermTarget, unit: Unit, showing: Bool, terminal: Bool, holder: UUID?) async {
        var typed = false
        defer { if !typed, let holder { launchFiles[holder] = nil } }
        if showing, acceptsFileDrop(target) {
            typed = showsTerminal(target)
            _ = await dropFiles(DroppedFiles(urls: staged), on: target, staged: true)?.value
            return
        }
        guard !mock else { return }
        if !terminal { terminalModes[target.id] = false }
        let scope = unit.unit_id.map { target.host + "|unit:" + $0 }
        guard let task = chat.attachFiles(staged, target: target, store: self, scope: scope, access: .transfer) else { return }
        let count = await task.value
        guard count > 0 else { return }
        setToast(Toast(message: StagedFiles.kept(count, on: target.title), hint: StagedFiles.hint(terminal: terminal), error: false))
    }

    func showModelPicker(_ host: String, _ unit: Unit) {
        openTerminal(host, unit.displayName, unit: unit)
        Task {
            try? await Task.sleep(for: .milliseconds(300))
            NotificationCenter.default.post(name: .airshipSessionChip, object: ComposerChipKey.model.rawValue)
        }
    }

    func canStartLane(_ draft: ThreadDraft) -> Bool {
        guard draft.editable, !draft.preparingAttachments, canMutate(draft.target.host), !machineRemoved(draft.target.host),
              let lane = draft.lane, !lane.role.isEmpty, let role = framework.laneRoles.first(where: { $0.name == lane.role }) else { return false }
        return role.ref?.type == "none" || role.accepts(ref: lane.ref)
    }

    func startLane(_ draft: ThreadDraft) async {
        guard canStartLane(draft), let lane = draft.lane else { return }
        var args = ["lane", lane.role]
        let ref = lane.ref.trimmingCharacters(in: .whitespacesAndNewlines)
        if !ref.isEmpty { args.append(ref) }
        args += ["--host", draft.target.host]
        if !draft.target.runtime.isEmpty { args += ["--runtime", draft.target.runtime] }
        if !draft.target.model.isEmpty { args += ["--model", draft.target.model] }
        if !draft.target.effort.isEmpty { args += ["--effort", draft.target.effort] }
        await beginLane(draft, LaneRequest(host: draft.target.host, args: args))?.value
    }

    private func beginLane(_ draft: ThreadDraft, _ request: LaneRequest) -> Task<Void, Never>? {
        guard draft.opened == nil, !draft.busy, !draft.preparingAttachments, canMutate(request.host) else { return nil }
        draft.requestedLane = request
        draft.starting(); draft.message = "Starting lane…"
        saveNewDraft(draft)
        return Task { await finishLane(draft, request) }
    }

    private func finishLane(_ draft: ThreadDraft, _ request: LaneRequest) async {
        let result = await cli.run(request.args, host: nil, timeout: 120)
        draft.command = request.args
        refresh()
        draft.busy = false; draft.message = ""
        guard result.succeeded else { draft.failure = result; return }
        draft.lane = nil
        await acceptStart(result, draft: draft, text: draft.text, staged: [], terminal: false)
    }
}

private struct StartSessionResult: Decodable { var unit: Unit? }
