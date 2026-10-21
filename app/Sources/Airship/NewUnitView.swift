import SwiftUI
import AppKit

struct CreateState {
    var kind = "agent"
    var name = ""
    var host = "local"
    var runtime = "claude"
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
            return ["lane", role, ref, "--host", host] + (tier.isEmpty ? [] : ["--tier", tier]) + flags.sorted().map { "--" + $0 }
        }
        var a = ["start", name, "--role", kind, "--runtime", runtime, "--host", host]
        if !cwd.isEmpty { a += ["--cwd", cwd] }
        if !prompt.isEmpty { a += ["--prompt", prompt] }
        if worktree { a += ["--worktree"] }
        return a + model.flags
    }
}

/// New unit (`default`, ⌘N): Orchestrator · Lane · Agent segments (⌘1/2/3, ⌘N cycles), the fields of §6.8,
/// the Model row opening a popover, Cancel ⎋ · Start ⌘⏎. Success opens the unit's terminal.
struct NewUnitView: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.dismiss) var dismiss
    @State private var state: CreateState
    @State private var models: [ModelEntry] = []
    @State private var defaults = ModelsDefaults()
    @State private var permissionsOpen = false
    @State private var command = ""
    @State private var busy = false
    @State private var runtimeInitialized = false
    @State private var refTouched = false
    @State private var failure: Envelope?
    @State private var recentsOpen = false
    private static let kinds = ["orchestrator", "lane", "agent"]
    init(kind: String) { _state = State(initialValue: CreateState(kind: kind)) }

    var body: some View {
        ASheet("New", width: .standard, busy: busy, onCancel: { dismiss() }, titleTrailing: {
            ASegmented(Self.kinds.map { ASegment($0, $0.capitalized) }, selection: $state.kind, size: .sm).frame(width: 280)
        }) {
            Group {
                if state.kind == "lane" { laneFields } else { agentFields }
                if let failure {
                    ErrorBlock(message: failure.error?.message ?? "Failed to start", hint: failure.error?.hint ?? failure.error?.details?.display,
                               command: "airship " + Shell.join(CLIArgs.full(state.argv(), host: nil)))
                    if let checks = failure.data(as: CheckReport.self)?.checks, !checks.isEmpty { CheckList(checks: checks) }
                }
            }
            .disabled(busy)
        } footer: {
            ASheetActions(primary: "Start", disabled: !valid || busy, loading: busy, disabledReason: invalidReason, onCancel: { dismiss() }, onPrimary: { Task { await start() } })
        }
        .background {
            ForEach(Array(Self.kinds.enumerated()), id: \.offset) { i, kind in ShortcutKey(KeyEquivalent(Character(String(i + 1)))) { state.kind = kind } }
            ShortcutKey("n") { state.kind = Self.kinds[((Self.kinds.firstIndex(of: state.kind) ?? 0) + 1) % Self.kinds.count] }
        }
        .task {
            state.host = state.kind == "lane" ? "auto" : store.hosts.first ?? "local"
            if let prefill = store.newPrefill { state.host = prefill.host; state.cwd = prefill.cwd; store.newPrefill = nil }
            state.role = store.framework.laneRoles.first?.name ?? ""
            state.name = Self.defaultName(kind: state.kind, taken: store.units.map { $0.1.displayName })
            await load()
        }
        .task(id: "\(state.host):\(state.runtime):\(state.kind)") { await load() }
        .onChange(of: state.kind) { _, kind in
            if kind != "lane", state.host == "auto" { state.host = store.hosts.first ?? "local" }
            if Self.kinds.contains(where: { state.name == Self.defaultName(kind: $0, taken: store.units.map { $0.1.displayName }) }) {
                state.name = Self.defaultName(kind: kind, taken: store.units.map { $0.1.displayName })
            }
            failure = nil
        }
        .onChange(of: store.framework.identity) { _, _ in if !store.framework.laneRoles.contains(where: { $0.name == state.role }) { state.role = store.framework.laneRoles.first?.name ?? "" } }
        .sheet(isPresented: $permissionsOpen) { PermissionsSheet(host: state.host, mode: store.permissions(state.host)?.mode).environment(store) }
    }

    /// "planner-N", "lane-N", "agent-N": the first free number per kind.
    static func defaultName(kind: String, taken: [String]) -> String {
        let stem = kind == "orchestrator" ? "planner" : kind == "lane" ? "lane" : "agent"
        var n = 1
        while taken.contains("\(stem)-\(n)") { n += 1 }
        return "\(stem)-\(n)"
    }

    // MARK: Fields

    private var hostRow: some View {
        HStack(spacing: Space.x12) {
            APopup(label: "Host", value: state.host == "auto" ? "Auto placement" : store.label(state.host), items: hostItems, selected: state.host)
            if state.host == "auto" {
                Info("The destination host's permission mode applies.")
            } else {
                PermissionBadge(host: state.host, permissions: store.permissions(state.host)) { permissionsOpen = true }
            }
            Spacer(minLength: 0)
        }
    }
    private var hostItems: [AMenuItem] {
        var items: [AMenuItem] = []
        if state.kind == "lane" { items.append(AMenuItem("Auto placement", id: "auto", subtitle: "Picks a host with capacity") { state.host = "auto" }) }
        items += store.hosts.map { h in
            AMenuItem(store.label(h), id: h, subtitle: PermissionMode(rawValue: store.permissions(h)?.mode ?? "")?.label ?? "Permissions unknown") { state.host = h }
        }
        return items
    }
    private var runtimeRow: some View {
        ALabelled("Runtime") {
            ASegmented([ASegment("claude", "Claude Code"), ASegment("codex", "Codex")], selection: $state.runtime, size: .sm).frame(maxWidth: 220)
        }
    }

    @ViewBuilder private var agentFields: some View {
        let local = store.inventory.first(where: { $0.id == state.host })?.isLocal == true
        AField("Name", text: $state.name, placeholder: state.kind == "orchestrator" ? "planner" : "agent-1", onSubmit: { Task { await start() } })
        hostRow
        runtimeRow
        if state.kind == "agent" {
            HStack(alignment: .bottom, spacing: Space.x8) {
                AField("Folder", text: $state.cwd, placeholder: "~/", mono: true, info: "Where the agent works. Empty means the home folder.")
                let recents = RecentFolders.list(host: state.host)
                if !recents.isEmpty {
                    AIconButton(.clock, size: .md, help: "Recent folders on \(store.label(state.host))") { recentsOpen = true }
                        .popover(isPresented: $recentsOpen, arrowEdge: .bottom) {
                            AMenu(items: recents.map { d in AMenuItem(FileEntry.abbreviated(d), id: d) { state.cwd = d } }, selected: state.cwd) { recentsOpen = false }
                        }
                }
                if local { AIconButton(.folder, size: .md, help: "Choose a folder…", action: chooseFolder) }
            }
            ACheck("New worktree", isOn: $state.worktree, info: "Starts in a fresh git worktree of the folder's repository, so the agent's changes stay on their own branch.")
        }
        ATextArea(state.kind == "orchestrator" ? "Goal" : "First prompt", text: $state.prompt,
                  placeholder: state.kind == "orchestrator" ? "What should it accomplish?" : "Optional", lines: 2...5)
        modelRow
    }

    @ViewBuilder private var laneFields: some View {
        let roles = store.framework.laneRoles
        if !roles.isEmpty {
            let role = roles.first { $0.name == state.role }
            APopup(label: "Role", value: role?.name ?? "Choose", items: roles.map { r in AMenuItem(r.name ?? "Unknown", id: r.name ?? "", subtitle: r.summary) { state.role = r.name ?? ""; refTouched = false } }, selected: state.role, info: role?.summary)
            AField("Ref", text: $state.ref, placeholder: role?.ref?.help ?? "Reference", mono: true, error: refError, onSubmit: { refTouched = true; Task { await start() } })
            let tiers = store.framework.tiers ?? []
            if !tiers.isEmpty {
                APopup(label: "Tier", value: state.tier.isEmpty ? "Role default" : state.tier,
                       items: [AMenuItem("Role default", id: "", subtitle: role?.default_tier) { state.tier = "" }] + tiers.map { t in AMenuItem(t.name ?? "", id: t.name ?? "", subtitle: t.use) { state.tier = t.name ?? "" } },
                       selected: state.tier)
            }
            ForEach((role?.flags ?? []).filter { $0.type == "bool" && $0.name != nil }, id: \.name) { flag in
                let name = flag.name ?? ""
                // Flags read as labels ("strict" → "Strict"); the raw flag stays in the Info popover.
                ACheck(Fmt.humanize(name), isOn: Binding(get: { state.flags.contains(name) }, set: { if $0 { state.flags.insert(name) } else { state.flags.remove(name) } }), info: flag.help ?? "Lane flag", code: "--\(name)")
            }
            hostRow
        } else {
            AField("Name", text: $state.name, placeholder: "check")
            AField("Command", text: $command, placeholder: "/usr/bin/true", mono: true, info: "The executable to run as a lane; arguments go below.")
            ATextArea("Arguments", text: $state.prompt, placeholder: "--flag", mono: true, info: "One argument per line.", lines: 2...4)
            hostRow
        }
    }

    private var modelRow: some View {
        let row = defaults.row(state.runtime, state.kind)
        let usingDefaults = state.model.flags.isEmpty
        let model = state.model.model.isEmpty ? row?.model ?? "Runtime default" : state.model.model
        let effort = state.model.effort.isEmpty ? row?.effort ?? "default" : state.model.effort
        let context = state.model.context.isEmpty ? row?.ctx_limit.map(Fmt.tokens) ?? "auto" : state.model.context
        // Inherited values read as a chooser, not a dimmed button: `text2` at full opacity with a "default" chip.
        return APopup(label: "Model", value: "\(model) · \(effort) · \(context)", help: usingDefaults ? "From Settings · choose to override" : "Model, effort and context for this unit",
                      muted: usingDefaults, badge: usingDefaults ? "default" : nil, maxWidth: 340) {
            APopoverBody(maxWidth: 320) {
                ModelControls(selection: $state.model, models: models, runtime: state.runtime, defaultLabel: "Default", defaultDetail: row?.model)
            }.frame(width: 320)
        }
    }

    private var refError: String? {
        guard refTouched, state.kind == "lane", !state.ref.isEmpty,
              let role = store.framework.laneRoles.first(where: { $0.name == state.role }), !role.accepts(ref: state.ref) else { return nil }
        return role.ref?.pattern.map { "Doesn't match \($0)" } ?? "Not a valid reference"
    }
    private var valid: Bool {
        if state.kind == "lane", !state.role.isEmpty { return store.framework.laneRoles.first(where: { $0.name == state.role })?.accepts(ref: state.ref) == true }
        return !state.name.isEmpty && (state.kind != "lane" || !command.isEmpty)
    }
    private var invalidReason: String? {
        if state.kind == "lane", !state.role.isEmpty {
            if state.ref.isEmpty { return "Enter a reference" }
            return store.framework.laneRoles.first(where: { $0.name == state.role })?.ref?.pattern.map { "Ref doesn't match \($0)" } ?? "Enter a valid reference"
        }
        if state.name.isEmpty { return "Enter a name" }
        if state.kind == "lane", command.isEmpty { return "Enter a command" }
        return nil
    }
    private func chooseFolder() {
        let p = NSOpenPanel(); p.canChooseDirectories = true; p.canChooseFiles = false; p.canCreateDirectories = true
        if p.runModal() == .OK { state.cwd = p.url?.path ?? "" }
    }

    // MARK: Data

    private func load() async {
        guard state.host != "auto" else { return }
        let host = state.host, runtime = state.runtime, kind = state.kind
        let (roster, rows) = await store.roster(host)
        guard state.host == host, state.runtime == runtime, state.kind == kind else { return }
        defaults = rows
        if !runtimeInitialized, let runtime = rows.role_runtimes?[state.kind] { state.runtime = runtime; runtimeInitialized = true }
        models = roster.hosts?.first(where: { $0.id == state.host })?.runtimes?[state.runtime]?.models ?? []
    }
    private func start() async {
        refTouched = true
        guard valid, !busy else { return }
        busy = true
        state.command = [command] + state.prompt.split(separator: "\n", omittingEmptySubsequences: false).filter { !$0.isEmpty }.map(String.init)
        let e = await store.action(state.argv())
        busy = false
        if e.succeeded {
            if state.kind != "lane", !state.cwd.isEmpty { RecentFolders.use(state.cwd, host: state.host) }
            let result = e.data?["unit"]
            let qualified = result?.string ?? result?["id"]?.string
            let parts = qualified?.split(separator: ":", maxSplits: 1).map(String.init)
            let host = result?["host"]?.string ?? e.data?["host"]?.string ?? (parts?.count == 2 ? parts?.first : nil) ?? (state.host == "auto" ? nil : state.host)
            let name = result?["name"]?.string ?? e.data?["name"]?.string ?? (parts?.count == 2 ? parts?.last : qualified) ?? (state.kind == "lane" ? nil : state.name)
            if let host, let name { store.openTerminal(host, name) }
            dismiss()
        } else { failure = e }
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
