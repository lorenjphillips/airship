import SwiftUI

struct SessionWorkspace: View {
    @Environment(AirshipStore.self) private var store
    let session: SessionLaunch
    var body: some View {
        GeometryReader { geometry in
            ScrollView {
                SessionBar(session: session)
                    .frame(width: geometry.size.width, alignment: .leading)
            }
            .frame(width: geometry.size.width, height: geometry.size.height, alignment: .topLeading)
        }.background(P.canvas)
    }
}

struct SessionBar: View {
    @Environment(AirshipStore.self) private var store
    @Bindable var session: SessionLaunch
    var composer = false
    @State private var chooser: String?
    @State private var lastChooser: String?
    @State private var model = ModelSelection()
    @State private var apply = "idle"

    private var models: [ModelEntry] { session.roster.hosts?.first(where: { $0.id == session.state.host })?.runtimes?[session.state.runtime]?.models ?? [] }
    private var modelDisplay: ModelDisplay {
        let selected = session.state.model
        let resolved = session.resolvedModel
        let defaults = session.defaults.row(session.state.runtime, session.state.kind)
        let identifier = !selected.model.isEmpty ? selected.model : !resolved.model.isEmpty ? resolved.model : defaults?.model ?? ""
        let provider = !selected.model.isEmpty ? selected.provider : !resolved.model.isEmpty ? resolved.provider : defaults?.provider ?? ""
        return ModelDisplay(model: identifier, provider: provider, runtime: session.state.runtime, models: models)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Space.x6) {
            if composer || session.expanded || !session.submitted {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: Space.x4) {
                        chip(session.state.kind.capitalized, "kind", editable: session.editable)
                        chip(session.state.runtime.isEmpty ? "Runtime" : RuntimeName.label(session.state.runtime), "runtime", editable: session.editable)
                        chip(store.label(session.state.host), "host", editable: session.editable)
                        chip(ProjectFolderPath.label(session.state.cwd), "folder", editable: session.editable)
                        chip(modelDisplay.name, "model", editable: !session.busy && !session.state.runtime.isEmpty)
                        if session.submitted && !composer {
                            AIconButton(.chevronDown, size: .sm, help: "Collapse session details") { session.expanded = false }
                        }
                    }.padding(.horizontal, Space.x12)
                }
                if !session.busy, let p = store.permissions(session.state.host), p.mode != "ask" {
                    Text(PermissionMark.label(p.mode)).textStyle(.caption).foregroundStyle(p.mode == "unattended" ? P.warnFg : P.text3).padding(.horizontal, Space.x20)
                }
            } else {
                HStack(spacing: Space.x8) {
                    Text([session.state.kind.capitalized, session.state.runtime.isEmpty ? nil : RuntimeName.label(session.state.runtime)].compactMap { $0 }.joined(separator: " · ")).textStyle(.caption).foregroundStyle(P.text3)
                    Spacer(minLength: 0)
                    AButton("Session", kind: .quiet, size: .sm, help: "Show session details and model controls") { session.expanded = true }
                }.padding(.horizontal, Space.x12)
            }
            if session.busy {
                HStack(spacing: Space.x6) {
                    ASpinner(size: 10, color: P.text3)
                    Text(session.message).textStyle(.caption).foregroundStyle(P.text3)
                }.padding(.horizontal, Space.x20)
            } else if let failure = session.failure {
                VStack(alignment: .leading, spacing: Space.x8) {
                    ErrorBlock(message: failure.error?.message ?? "Could not start", hint: failureHint(failure),
                               command: failureCommand(failure))
                    HStack(spacing: Space.x8) {
                        if session.startUncertain {
                            AButton("Check original start", kind: .secondary, size: .sm) { Task { await store.inspectStart(session) } }
                        }
                        if failure.code == "no_capacity" {
                            AButton("Raise Limit…", kind: .secondary, size: .sm, help: "Open Settings › Hosts to change how many sessions this host runs at once") {
                                store.settingsTab = "Hosts"; store.settingsOpen = true
                            }
                        }
                        if !session.submitted && !session.startUncertain {
                            if failure.code == "invalid_value" {
                                AButton("Choose folder…", kind: .secondary, size: .sm, help: "Choose an existing folder on this machine") { openChooser("folder") }
                            }
                            AButton("Retry", kind: .secondary, size: .sm, help: "Retry this session") { store.retrySession(session) }
                            if let host = store.hosts.first(where: { canTake($0) }) {
                                AButton("Try " + store.label(host), kind: .quiet, size: .sm, help: "Retry on another host") { store.retrySession(session, host: host) }
                            }
                            if let rt = ["claude", "codex"].first(where: { $0 != session.state.runtime }) {
                                AButton("Try " + RuntimeName.label(rt), kind: .quiet, size: .sm, help: "Retry with another runtime") { store.retrySession(session, runtime: rt) }
                            }
                        }
                    }
                }.padding(.horizontal, Space.x20).padding(.bottom, Space.x8)
            } else if !session.message.isEmpty {
                Text(session.message).textStyle(.caption).foregroundStyle(P.text2).padding(.horizontal, Space.x20).textSelection(.enabled)
            }
            if session.laneOpen { laneInputs.padding(.horizontal, Space.x20).padding(.bottom, Space.x8) }
        }
        .onReceive(NotificationCenter.default.publisher(for: .airshipSessionChip)) { note in
            guard let delta = note.object as? Int, !session.busy else { return }
            let keys = editableChips
            guard !keys.isEmpty else { return }
            session.expanded = true
            let current = (chooser ?? lastChooser).flatMap { keys.firstIndex(of: $0) }
            let index = current.map { ($0 + delta + keys.count) % keys.count } ?? (delta > 0 ? 0 : keys.count - 1)
            openChooser(keys[index])
        }
        .padding(.vertical, composer || !session.submitted || session.expanded ? Space.x6 : 0)
        .overlay(alignment: .bottom) { if !composer { Hairline() } }
        .background(composer ? Color.clear : P.canvas)
        .overlay(alignment: .topLeading) {
            if session.previewPopover {
                runtimeMenu.padding(Space.x6).frame(width: 210).background(P.raised, in: RoundedRectangle(cornerRadius: Radius.r3))
                    .stroked(P.borderStrong, radius: Radius.r3).padding(.top, 36).padding(.leading, 130)
            }
        }
    }

    private func chip(_ value: String, _ key: String, editable: Bool) -> some View {
        SessionChip(value: value, editable: editable, help: Shortcuts.help(key.capitalized + "; previous " + (Shortcuts.key(.sessionPrevious) ?? ""), .sessionNext), modelDisplay: key == "model" ? modelDisplay : nil) {
            openChooser(key)
        }
        .frame(maxWidth: key == "folder" ? Space.scaled(116) : key == "model" ? Space.scaled(160) : nil)
        .popover(isPresented: Binding(get: { chooser == key }, set: { if !$0 { chooser = nil; refocus() } }), arrowEdge: .bottom) {
            chooserContent(key)
        }
    }

    private var editableChips: [String] {
        if session.busy { return [] }
        if !session.editable { return session.state.runtime.isEmpty ? [] : ["model"] }
        return ["kind", "runtime", "host", "folder"] + (session.state.runtime.isEmpty ? [] : ["model"])
    }
    private func openChooser(_ key: String) {
        model = session.state.model
        if session.submitted, let target = session.target,
           let unit = store.units.first(where: { $0.0 == target.host && $0.1.displayName == target.target })?.1 {
            model = ModelSelection(model: unit.model ?? "", effort: unit.effort ?? "", context: unit.ctx_limit.map(String.init) ?? "", provider: unit.provider ?? "")
        }
        chooser = key; lastChooser = key
        if KeyRouter.debug { NSLog("Airship keys: session chip %@", key) }
    }

    @ViewBuilder private func chooserContent(_ key: String) -> some View {
        switch key {
        case "kind":
            AMenu(items: ["orchestrator", "agent", "lane"].map { kind in
                AMenuItem(kind.capitalized, id: kind) {
                    guard kind != session.state.kind else { chooser = nil; refocus(); return }
                    change { $0.kind = kind; $0.role = ""; $0.ref = ""; $0.runtime = ""; $0.model = ModelSelection() }
                }
            }, selected: session.state.kind) { chooser = nil; refocus() }
        case "runtime": runtimeMenu
        case "host":
            AMenu(items: store.hosts.map { host in AMenuItem(store.label(host), id: host) {
                guard host != session.state.host else { chooser = nil; refocus(); return }
                change { $0.host = host; $0.runtime = ""; $0.model = ModelSelection() }
            } }, selected: session.state.host) { chooser = nil; refocus() }
        case "folder":
            ProjectPicker(host: session.state.host, current: session.state.cwd, projects: session.projects) { path, host in
                guard host == session.state.host, session.editable else { return }
                session.folderExplicit = true; session.folderChoices[host] = path
                if session.state.cwd == path { store.saveNewDraft(session) }
                change { $0.cwd = path }
            }
        default:
            APopoverBody(maxWidth: 320) {
                ModelControls(selection: $model, models: models, runtime: session.state.runtime, defaultLabel: session.submitted ? "Keep current" : "Default")
                if session.submitted {
                    APopup(value: ModelApply.label(apply), items: ModelApply.options.map { option in AMenuItem(option.label, id: option.id) { apply = option.id } }, selected: apply)
                    Text("Model and effort restart the same conversation. Context applies as reported by the CLI.").textStyle(.caption).foregroundStyle(P.text3)
                }
                AButton("Apply", kind: .primary, size: .sm, help: "Apply model, effort and context") { saveModel() }
            }.frame(width: 320)
        }
    }

    private var runtimeMenu: some View {
        AMenu(items: ["claude", "codex"].map { rt in
            let runtime = session.roster.hosts?.first(where: { $0.id == session.state.host })?.runtimes?[rt]
            return AMenuItem(RuntimeName.label(rt), id: rt, subtitle: runtime?.installed == false ? "Not installed on this host" : nil) {
                guard rt != session.state.runtime else { chooser = nil; refocus(); return }
                change { $0.runtime = rt; $0.model = ModelSelection() }
            }
        }, selected: session.state.runtime) { chooser = nil; session.previewPopover = false; refocus() }
    }

    @ViewBuilder private var laneInputs: some View {
        let roles = store.framework.laneRoles
        VStack(alignment: .leading, spacing: Space.x8) {
            if roles.isEmpty {
                Text("This framework has no lane roles.").textStyle(.small).foregroundStyle(P.text2)
                AButton("Done", kind: .quiet, size: .sm, help: "Return to the session") { session.laneOpen = false; refocus() }
            } else {
                HStack(alignment: .bottom, spacing: Space.x8) {
                    APopup(value: session.state.role.isEmpty ? "Role" : session.state.role,
                           items: roles.map { role in AMenuItem(role.name ?? "Role", id: role.name ?? "", subtitle: role.summary) { session.state.role = role.name ?? "" } }, selected: session.state.role)
                    AField(text: $session.state.ref, placeholder: roles.first(where: { $0.name == session.state.role })?.ref?.help ?? "Reference", mono: true)
                    AButton("Start lane", kind: .primary, size: .sm, help: "Start this framework lane", action: startLane)
                        .disabled(!validLane || session.busy)
                    AButton("Cancel", kind: .quiet, size: .sm, help: "Cancel lane choices") { session.laneOpen = false; refocus() }
                }
            }
        }
    }
    private var validLane: Bool {
        guard let role = store.framework.laneRoles.first(where: { $0.name == session.state.role }) else { return false }
        return role.ref?.type == "none" || role.accepts(ref: session.state.ref)
    }
    private func startLane() {
        var next = session.state; next.kind = "lane"; next.ref = next.ref.trimmingCharacters(in: .whitespacesAndNewlines)
        if next.role.isEmpty { next.role = store.framework.laneRoles.first?.name ?? "" }
        session.laneOpen = false; session.frameworkDispatch = true
        Task {
            await session.resolution?.value
            await store.replaceSession(session, with: next)
            if let target = session.target, session.failure == nil, !store.mock {
                store.sessionPreferences.removeObject(forKey: "newDraft.v1")
                store.chat.keepFirstDraft(session.text, target: target, store: store, unit: session.launchedUnit)
                session.text = ""
            }
        }
    }
    private func change(_ mutate: (inout CreateState) -> Void) {
        var next = session.state; mutate(&next); chooser = nil; session.previewPopover = false
        if next.host != session.state.host, session.target != nil {
            if session.folderExplicit { session.folderChoices[session.state.host] = session.state.cwd }
            next.cwd = session.folderChoices[next.host] ?? "~"
            session.folderExplicit = session.folderChoices[next.host] != nil
        }
        if next.host != session.state.host || next.kind != session.state.kind { session.rememberRuntime = false }
        else if next.runtime != session.state.runtime { session.rememberRuntime = true }
        guard next.kind != session.state.kind || next.host != session.state.host || next.runtime != session.state.runtime || next.cwd != session.state.cwd || next.model != session.state.model else { refocus(); return }
        if session.target == nil { store.editDraft(session, next); refocus(); return }
        Task { await store.replaceSession(session, with: next) }
    }
    private func saveModel() {
        chooser = nil
        if !session.submitted { change { $0.model = model }; return }
        guard let target = session.target else { return }
        guard let owner = session.launchedUnit else { return }
        let previous = store.units.first { $0.0 == target.host && $0.1.conversationBinding == owner.conversationBinding && (owner.unit_id != nil || $0.1.displayName == target.target) }?.1 ?? owner
        let original = ModelSelection(model: previous.model ?? "", effort: previous.effort ?? "", context: previous.ctx_limit.map(String.init) ?? "", provider: previous.provider ?? "")
        let args = model.unitArgv(owner.commandTarget, apply: apply, previous: original)
        guard !model.changedFlags(from: original).isEmpty else { refocus(); return }
        Task {
            session.busy = true
            let result = await store.cli.run(args, host: target.host)
            store.refresh(); session.busy = false
            session.command = CLIArgs.full(args, host: target.host)
            session.failure = result.succeeded ? nil : result
            session.message = store.message(of: result)
            if result.succeeded { session.state.model = model }
            refocus()
        }
    }
    /// Another reachable host that accepts this kind of session and reports a free slot.
    private func canTake(_ host: String) -> Bool {
        guard host != session.state.host, let frame = store.frames[host], frame.reachable != false else { return false }
        if let accepts = store.inventory.first(where: { $0.id == host })?.accepts ?? frame.capacity?.accepts,
           !accepts.contains(session.state.kind) { return false }
        guard let cap = frame.capacity, let slots = cap.slots else { return true }
        return (cap.used ?? 0) + (cap.reserved ?? 0) < slots
    }

    private func failureHint(_ failure: Envelope) -> String? {
        if let hint = failure.error?.hint { return hint }
        switch failure.code {
        case "runtime_not_installed", "runtime_logged_out": return "Choose an installed, signed-in runtime or try another host."
        case "no_capacity": return "Raise this host's limit in Settings › Hosts, stop an idle session, or try another host."
        case "unreachable", "timeout": return "Check the host connection, then retry or choose another host."
        default: return failure.error?.details?.display
        }
    }
    private func failureCommand(_ failure: Envelope) -> String {
        if session.startUncertain {
            return failure.error?.details?["inspect"]?.string ?? "airship ls --host " + Shell.q(session.state.host)
        }
        return "airship " + Shell.join(CLIArgs.full(session.command, host: nil))
    }
    private func refocus() { NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil) }
}
