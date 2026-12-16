import SwiftUI
import AppKit

enum ComposerChipKey: String, CaseIterable {
    case place = "where", agent, model

    func menu(draft: Bool) -> ComposerMenu {
        switch self {
        case .place: draft ? .projects : .folderActions
        case .agent: .agents
        case .model: .models
        }
    }

    var shortcut: ShortcutID {
        switch self {
        case .place: .pickWhere
        case .agent: .pickAgent
        case .model: .pickModel
        }
    }
}

enum ComposerMenu: CGFloat {
    case projects = 520, folderActions = 300, agents = 440, models = 340

    var width: CGFloat { Space.scaled(rawValue) }

    @MainActor var attachmentRect: CGRect {
        CGRect(x: 0, y: 0, width: width, height: SessionChip.height)
    }
}

private extension SessionChip {
    func menuPopover<Content: View>(_ menu: ComposerMenu, isPresented: Binding<Bool>, @ViewBuilder content: @escaping () -> Content) -> some View {
        popover(isPresented: isPresented, attachmentAnchor: .rect(.rect(menu.attachmentRect)), arrowEdge: .top, content: content)
    }
}

struct AgentFinder: View {
    @Environment(AirshipStore.self) private var store
    let host: String
    var runtime: String? = nil
    let selected: (runtime: String, account: String)
    let choose: (_ runtime: String, _ account: String, _ keys: FinderKeys) -> Void
    let close: () -> Void

    var body: some View {
        AFinder(placeholder: runtime == nil ? "Agent or account" : "Account", width: ComposerMenu.agents.width, listHeight: Space.scaled(260),
                emptyText: "No agents reported for " + store.label(host),
                sections: { state in
                    [FinderSection(id: "agents", items: FinderState.filter(AgentRows.items(host: host, snapshot: store.launchCatalog.snapshot, runtime: runtime, selected: selected), query: state.query))]
                }, onSelect: { item, keys in
                    let parts = AgentRows.parse(item.id)
                    choose(parts.runtime, parts.account, keys)
                }, onClose: close) {
            Hairline()
            HStack {
                AButton("Accounts…", kind: .quiet, size: .sm, help: "Add, sign in or remove accounts") {
                    close()
                    store.settingsTab = "Accounts"; store.settingsOpen = true
                }
                Spacer(minLength: 0)
            }.padding(.horizontal, Space.x8).frame(height: Space.scaled(32))
        }
    }
}

struct ModelFinder: View {
    let agent: LaunchAgent?
    let model: String
    let effort: String
    var provider = ""
    var defaultTitle = "Default"
    var hint: String? = nil
    let choose: (_ model: String, _ provider: String, _ keys: FinderKeys) -> Void
    let setEffort: (String) -> Void
    let close: () -> Void

    var body: some View {
        let efforts = ModelRows.efforts(agent: agent, model: model, provider: provider)
        AFinder(placeholder: "Model", width: ComposerMenu.models.width, listHeight: Space.scaled(280),
                sections: { state in
                    ModelRows.sections(agent: agent, selected: model, provider: provider, effort: effort, defaultTitle: defaultTitle, query: state.query)
                }, onStep: { _, delta in
                    guard !efforts.isEmpty else { return false }
                    setEffort(ModelRows.step(effort, by: delta, efforts: efforts)); return true
                }, onSelect: { item, keys in
                    let selected = ModelRows.selection(item.id, agent: agent)
                    choose(selected.model, selected.provider, keys)
                }, onClose: close) {
            if !efforts.isEmpty || hint != nil {
                Hairline()
                VStack(alignment: .leading, spacing: Space.x6) {
                    if !efforts.isEmpty {
                        HStack(spacing: Space.x4) {
                            Text("Effort").textStyle(.caption).foregroundStyle(P.text3)
                            ForEach([""] + efforts, id: \.self) { option in
                                Button { setEffort(option) } label: {
                                    Text(option.isEmpty ? "Default" : option.capitalized).textStyle(.captionMedium)
                                        .foregroundStyle(option == effort ? P.text : P.text2)
                                        .padding(.horizontal, Space.x8).frame(height: Space.scaled(22))
                                        .background(option == effort ? P.active : .clear, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
                                        .contentShape(Rectangle())
                                }.buttonStyle(.plain).accessibilityAddTraits(option == effort ? [.isButton, .isSelected] : .isButton)
                            }
                            Spacer(minLength: 0)
                            HStack(spacing: Space.x2) { KeyCap("←", dim: true); KeyCap("→", dim: true) }
                        }
                    }
                    if let hint { Text(hint).textStyle(.caption).foregroundStyle(P.text3).lineLimit(2) }
                }.padding(.horizontal, Space.x12).padding(.vertical, Space.x6)
            }
        }
    }
}

struct DraftComposerBar: View {
    @Environment(AirshipStore.self) private var store
    @Bindable var draft: ThreadDraft
    @State private var open: ComposerChipKey?
    @State private var last: ComposerChipKey?

    private var snapshot: LaunchSnapshot { store.launchCatalog.snapshot }
    private var host: LaunchHost? { snapshot.host(draft.target.host) }
    private var agent: LaunchAgent? { host?.agent(runtime: draft.target.runtime, account: draft.target.account) }
    private var editable: Bool { !draft.busy && draft.opened == nil }

    var body: some View {
        let target = draft.target
        let multiple = LaunchResolver.multipleAccounts(snapshot, host: target.host, runtime: target.runtime)
        HStack(spacing: Space.x4) {
            chip(.place, ComposerLabels.place(cwd: target.cwd, host: store.label(target.host)) + (target.worktree ? " · worktree" : ""), help: "Project folder and machine",
                 symbol: "folder", dot: host.map { !$0.isReachable ? P.badDot : $0.capacity?.free == false ? P.warnDot : P.okDot })
            chip(.agent, ComposerLabels.agent(runtime: target.runtime, account: target.account, multiple: multiple), help: "Agent and account", brand: ComposerLabels.brand(target.runtime))
            chip(.model, ComposerLabels.model(LaunchResolver.effectiveModel(target, agent: agent), effort: LaunchResolver.effectiveEffort(target, agent: agent), agent: agent, provider: LaunchResolver.effectiveProvider(target, agent: agent)), help: "Model and effort")
        }
        .onReceive(NotificationCenter.default.publisher(for: .airshipSessionChip)) { note in
            guard editable else { return }
            if let name = note.object as? String, let key = ComposerChipKey(rawValue: name) { show(open == key ? nil : key); return }
            guard let delta = note.object as? Int else { return }
            let keys = ComposerChipKey.allCases
            let current = (open ?? last).flatMap { keys.firstIndex(of: $0) }
            show(keys[current.map { ($0 + delta + keys.count) % keys.count } ?? (delta > 0 ? 0 : keys.count - 1)])
        }
    }

    private func chip(_ key: ComposerChipKey, _ value: String, help: String, symbol: String? = nil, brand: String? = nil, dot: Color? = nil) -> some View {
        SessionChip(value: value, editable: editable, help: help, symbol: symbol, brand: brand, dot: dot, key: Shortcuts.key(key.shortcut), fixed: true) { show(key) }
            .menuPopover(key.menu(draft: true), isPresented: Binding(get: { open == key }, set: { if !$0, open == key { open = nil; refocus() } })) { finder(key) }
    }

    private func show(_ key: ComposerChipKey?) {
        open = key
        if let key { last = key } else { refocus() }
    }

    @ViewBuilder private func finder(_ key: ComposerChipKey) -> some View {
        switch key {
        case .place:
            ProjectFinder(current: draft.target, choose: { host, path, keys in
                store.editDraft(draft) { $0.host = host; $0.cwd = path; $0.worktree = keys.contains(.alternate) }
                if !keys.contains(.keepOpen) { show(nil) }
            }, close: { show(nil) })
        case .agent:
            AgentFinder(host: draft.target.host, selected: (draft.target.runtime, draft.target.account), choose: { runtime, account, keys in
                store.editDraft(draft) { $0.runtime = runtime; $0.account = account }
                if !keys.contains(.keepOpen) { show(nil) }
            }, close: { show(nil) })
        case .model:
            ModelFinder(agent: agent, model: draft.target.model, effort: draft.target.effort, provider: draft.target.provider, choose: { model, provider, keys in
                store.editDraft(draft) { $0.model = model; $0.provider = provider }
                if !keys.contains(.keepOpen) { show(nil) }
            }, setEffort: { effort in store.editDraft(draft) { $0.effort = effort } }, close: { show(nil) })
        }
    }

    private func refocus() { NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil) }
}

struct UnitComposerBar: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    let unit: Unit
    @State private var open: ComposerChipKey?
    @State private var last: ComposerChipKey?
    @State private var busy = false

    private var snapshot: LaunchSnapshot { store.launchCatalog.snapshot }
    private var runtime: String { unit.runtime ?? "" }
    private var account: String { unit.account ?? "" }
    private var agent: LaunchAgent? { snapshot.host(term.host)?.agent(runtime: runtime, account: account) }
    private var multiple: Bool { LaunchResolver.multipleAccounts(snapshot, host: term.host, runtime: runtime) }
    private var live: Bool { unit.isAlive && store.canMutate(term.host) && !busy }
    private func pending(_ field: String) -> String? { unit.pending?[field]?.string.flatMap { $0.isEmpty ? nil : $0 } }
    private var selectedProvider: String { unit.pending?["provider"]?.string ?? unit.provider ?? "" }

    var body: some View {
        HStack(spacing: Space.x4) {
            chip(.place, ComposerLabels.place(cwd: unit.dir ?? "~", host: store.label(term.host)), help: "Folder and machine", editable: true, symbol: "folder")
            if !runtime.isEmpty {
                chip(.agent, ComposerLabels.agent(runtime: runtime, account: account, multiple: multiple), help: multiple ? "Switch account" : "Agent", editable: live && multiple, brand: ComposerLabels.brand(runtime))
                chip(.model, ComposerLabels.model(pending("model") ?? unit.model ?? "", effort: pending("effort") ?? unit.effort ?? "", agent: agent, provider: selectedProvider) + (unit.hasPending ? " · pending" : ""),
                     help: unit.model_warning ?? (unit.hasPending ? "Change applies when the agent is next idle" : "Model and effort"), editable: live)
            }
            if busy { ASpinner(size: 10, color: P.text3) }
        }
        .onReceive(NotificationCenter.default.publisher(for: .airshipSessionChip)) { note in
            let keys = ComposerChipKey.allCases.filter { $0 == .place || ($0 == .agent && live && multiple) || ($0 == .model && live && !runtime.isEmpty) }
            if let name = note.object as? String, let key = ComposerChipKey(rawValue: name), keys.contains(key) { show(open == key ? nil : key); return }
            guard let delta = note.object as? Int, !keys.isEmpty else { return }
            let current = (open ?? last).flatMap { keys.firstIndex(of: $0) }
            show(keys[current.map { ($0 + delta + keys.count) % keys.count } ?? (delta > 0 ? 0 : keys.count - 1)])
        }
    }

    private func chip(_ key: ComposerChipKey, _ value: String, help: String, editable: Bool, symbol: String? = nil, brand: String? = nil) -> some View {
        SessionChip(value: value, editable: editable, help: help, symbol: symbol, brand: brand, key: Shortcuts.key(key.shortcut), fixed: true) { show(key) }
            .menuPopover(key.menu(draft: false), isPresented: Binding(get: { open == key }, set: { if !$0, open == key { open = nil; refocus() } })) { finder(key) }
    }

    private func show(_ key: ComposerChipKey?) {
        open = key
        if let key { last = key } else { refocus() }
    }

    @ViewBuilder private func finder(_ key: ComposerChipKey) -> some View {
        switch key {
        case .place:
            AFinder(placeholder: "Folder actions", width: ComposerMenu.folderActions.width, sections: { state in
                [FinderSection(id: "place", items: FinderState.filter(placeItems, query: state.query))]
            }, onSelect: { item, _ in show(nil); place(item.id) }, onClose: { show(nil) })
        case .agent:
            AgentFinder(host: term.host, runtime: runtime, selected: (runtime, account), choose: { _, next, _ in
                show(nil)
                guard AccountID.name(next) != AccountID.name(account) else { return }
                switchAccount(next)
            }, close: { show(nil) })
        case .model:
            ModelFinder(agent: agent, model: pending("model") ?? unit.model ?? "", effort: pending("effort") ?? unit.effort ?? "", provider: selectedProvider, defaultTitle: "Keep " + ComposerLabels.model(unit.model ?? "", effort: "", agent: agent, provider: unit.provider ?? ""),
                        hint: "Applies when the agent is next idle. Hold ⌥ to apply now.", choose: { model, provider, keys in
                show(nil)
                guard let flags = UnitSettings.modelFlags(model, provider: provider, currentModel: pending("model") ?? unit.model ?? "", currentProvider: selectedProvider) else { return }
                apply(flags, now: keys.contains(.alternate),
                      done: ComposerLabels.model(model, effort: "", agent: agent, provider: provider))
            }, setEffort: { effort in
                guard !effort.isEmpty, effort != unit.effort else { return }
                show(nil)
                apply(["--effort", effort], now: NSEvent.modifierFlags.contains(.option), done: effort.capitalized + " effort")
            }, close: { show(nil) })
        }
    }

    private var placeItems: [FinderItem] {
        var items: [FinderItem] = []
        if store.inventory.first(where: { $0.id == term.host })?.isLocal == true {
            items.append(FinderItem(id: "explorer", title: store.explorerOpen ? "Hide Explorer" : "Reveal in Explorer", icon: .symbol("sidebar.right")))
        }
        items.append(FinderItem(id: "copy", title: "Copy path", subtitle: ProjectPath.abbreviated(unit.dir ?? "~"), icon: .symbol("doc.on.doc"), monoSubtitle: true))
        items.append(FinderItem(id: "shell", title: "Open Shell here", icon: .symbol("terminal")))
        items.append(FinderItem(id: "new", title: "New thread here", icon: .symbol("plus")))
        if unit.isDraggable {
            items += store.hosts.filter { $0 != term.host }.map { FinderItem(id: "move|" + $0, title: "Move to " + store.label($0), icon: .symbol("arrow.right.circle")) }
        }
        return items
    }

    private func place(_ id: String) {
        switch id {
        case "explorer": store.toggleExplorer()
        case "copy": copyText(unit.dir ?? "~")
        case "shell": store.openShell(term.host, term.target, title: store.displayTitle(term))
        case "new": store.beginNew(host: term.host, folder: unit.dir)
        default:
            guard id.hasPrefix("move|") else { return }
            store.sheet = .move(PendingMove(source: MoveSource(host: term.host, name: unit.displayName, unitID: unit.unit_id), to: String(id.dropFirst(5))))
        }
    }

    private func apply(_ flags: [String], now: Bool, done: String) {
        busy = true
        Task {
            await store.applyUnitSetting(flags, unit: unit, host: term.host, now: now, done: done)
            busy = false
        }
    }

    private func switchAccount(_ next: String) {
        busy = true
        Task {
            let result = await store.action(UnitAccount.restartArgv(unit, account: next), host: term.host, silent: true)
            busy = false
            if result.succeeded {
                store.setToast(Toast(message: "Continuing on " + AccountID.name(next), error: false))
                store.refreshLaunchCatalog(force: true)
            }
        }
    }

    private func refocus() { NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil) }
}

extension AirshipStore {
    @discardableResult func applyUnitSetting(_ flags: [String], unit: Unit, host: String, now: Bool, done: String) async -> Envelope {
        let result = await action(UnitSettings.argv(unit.displayName, flags: flags, now: now), host: host, silent: true)
        if result.succeeded, message(of: result).isEmpty {
            setToast(Toast(message: done + (now ? " now" : " from the next turn"), error: false))
        }
        return result
    }
}
