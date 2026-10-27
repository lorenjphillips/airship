import SwiftUI

enum PermissionMode: String, CaseIterable, Identifiable {
    case ask, auto, unattended
    var id: String { rawValue }
    var label: String { PermissionMark.label(rawValue) }
    /// One short clause per mode (system.md §6.8).
    var explanation: String {
        switch self {
        case .ask: return "Agents ask before running tools"
        case .auto: return "The runtime approves routine actions, asks about risky ones"
        case .unattended: return "Any command, no sandbox, no questions"
        }
    }
    /// Lives behind the row's `Info`, never inline.
    var risk: String {
        switch self {
        case .ask: return "Work may wait for you at permission prompts."
        case .auto: return "The reviewer can approve a command you would have refused."
        case .unattended: return "Commands can delete files, expose secrets or change remote services. Use only on a machine you would let a stranger type on."
        }
    }
    var rank: Int { Self.allCases.firstIndex(of: self)! }
    static func apply(from old: String?, to mode: PermissionMode) -> String { mode.rank < (PermissionMode(rawValue: old ?? "ask") ?? .ask).rank ? "idle" : "next-restart" }
}

enum PermissionApply {
    static let options: [(id: String, label: String)] = [("idle", "At next idle"), ("next-restart", "At next restart"), ("now", "Now")]
    static func label(_ id: String) -> String { options.first { $0.id == id }?.label ?? id }
    /// The toast's tail: "3 restart at next idle".
    static func phrase(_ id: String) -> String { id == "now" ? "now" : id == "idle" ? "at next idle" : "at next restart" }
}

struct PermissionChange: Equatable {
    var host: String
    var mode: PermissionMode
    var apply = "next-restart"
    var typed = ""
    var previous: String?
    var needsConfirmation: Bool { mode.rank > (PermissionMode(rawValue: previous ?? "ask") ?? .ask).rank }
    var canConfirm: Bool { !needsConfirmation || typed == host }
    func samePolicy(as other: PermissionChange?) -> Bool { other.map { host == $0.host && mode == $0.mode && apply == $0.apply } ?? false }
    func argv(dryRun: Bool = false) -> [String] {
        var a = ["host", "set", host, "--permissions", mode.rawValue, "--apply", apply]
        if dryRun { a += ["--dry-run"] }
        else if mode != .ask && typed == host { a += ["--confirm", "\(mode.rawValue) \(host)"] }
        return a
    }
}

/// The permission pill of a host header, Settings row or sheet: a `PermissionMark` with its label on an `APill`
/// that opens the Permissions sheet. Stale or degraded policy adds the warn dot with the reason as tooltip (§3.9).
struct PermissionBadge: View {
    let host: String
    let permissions: HostPermissions?
    var action: (() -> Void)?
    var body: some View {
        let mode = PermissionMode(rawValue: permissions?.mode ?? "")
        APill(help: tooltip, key: action == nil ? nil : Shortcuts.key(.permissions), action: { action?() }) {
            if let mode { PermissionMark(mode.rawValue, stale: staleReason) }
            else {
                HStack(spacing: Space.x4) {
                    Circle().stroke(P.text4, style: StrokeStyle(lineWidth: 1.25, dash: [2, 2])).frame(width: 7, height: 7).frame(width: 10, height: 10)
                    Text("Unknown").textStyle(.captionMedium).foregroundStyle(P.text3).fixedSize()
                }.frame(height: 20)
            }
        }
        .disabled(action == nil)
        .accessibilityLabel("\(host): \(mode?.label ?? "permissions unknown")")
    }
    private var staleReason: String? {
        if permissions?.policy_stale == true { return "\(host) hasn't received the change yet (unreachable)" }
        if let degraded = permissions?.degraded, !degraded.isEmpty { return degraded.map { "\($0.key): \($0.value)" }.sorted().joined(separator: "\n") }
        return nil
    }
    private var tooltip: String {
        if let staleReason { return staleReason }
        let mode = PermissionMode(rawValue: permissions?.mode ?? "")
        let text = mode.map { "\($0.label) · \($0.explanation)" } ?? "Waiting for host policy"
        return action == nil ? text : "\(text) · Permissions…"
    }
}

/// Permissions (§6.8): three radio rows, Affects, Apply, typed confirmation when loosening, Undo in the footer.
/// The primary stays disabled until the dry run for the current choice has returned.
struct PermissionsSheet: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.dismiss) var dismiss
    let host: String
    @State private var change: PermissionChange
    @State private var plan: PermissionPlan?
    @State private var flags: [String: [String: [String]]] = [:]
    @State private var busy = false
    @State private var reviewed: PermissionChange?
    @State private var reviewID = UUID()
    @State private var error: Envelope?
    init(host: String, mode: String?, currentMode: String? = nil) { self.host = host; _change = State(initialValue: PermissionChange(host: host, mode: PermissionMode(rawValue: mode ?? "ask") ?? .ask, previous: currentMode ?? mode)) }

    var body: some View {
        let pending = reviewed == nil && error == nil
        ASheet("Permissions", subtitle: subtitle, width: .standard, busy: busy, onCancel: { dismiss() }) {
            VStack(alignment: .leading, spacing: Space.x2) {
                ForEach(PermissionMode.allCases) { mode in
                    SheetRadioRow(mode.label, detail: mode.explanation, info: "What can go wrong: \(mode.risk)", code: flagsText(mode),
                                  selected: change.mode == mode,
                                  mark: { PermissionMark(mode.rawValue, showLabel: false) }) { select(mode) }
                }
            }
            ALabelled("Affects") { affects }
            APopup(label: "Apply", value: PermissionApply.label(change.apply), items: applyItems, selected: change.apply,
                   info: "Now interrupts the current turn. At next idle waits for each unit to finish what it is doing; at next restart changes nothing until a unit restarts.")
            if change.needsConfirmation {
                AField("Type \(host) to confirm", text: $change.typed, placeholder: host, mono: true, info: change.mode.risk)
            }
            if let error {
                ErrorBlock(message: error.error?.message ?? "Could not change policy", hint: error.error?.hint,
                           command: "airship " + Shell.join(CLIArgs.full(change.argv(), host: nil)),
                           retry: { Task { await dryRun() } }, retryLabel: "Check again")
            }
        } footer: {
            ASheetActions(primary: primaryLabel, primaryKind: change.mode == .unattended ? .destructiveFilled : .primary,
                          disabled: busy || pending || !canSave, loading: busy || pending, disabledReason: disabledReason,
                          leading: { undo }, onCancel: { dismiss() }, onPrimary: { Task { await save() } })
        }
        .task { await load() }
        .task(id: "\(change.mode.rawValue):\(change.apply)") { await dryRun() }
    }

    private var subtitle: String { let l = store.label(host); return l == host ? host : "\(l) · \(host)" }
    /// The host's mode as far as the sheet knows it: the dry run's `from` once it answers, else the store's
    /// policy from the first frame. Nil until either is known, and the primary stays off until then.
    private var current: String? { change.previous ?? store.permissions(host)?.mode }
    /// The chosen mode is the host's mode already: nothing to save, so the primary stays off (⌘⏎ is never a no-op).
    private var unchanged: Bool { current != nil && change.mode.rawValue == current }
    private var canSave: Bool { current != nil && change.canConfirm && change.samePolicy(as: reviewed) && !unchanged }
    private var primaryLabel: String { change.mode == .unattended ? "Turn on Unattended" : "Use \(change.mode.label)" }
    private var disabledReason: String? {
        if error != nil { return "The preview failed · check again" }
        if current == nil { return "Reading the host's policy" }
        if unchanged { return "Already \(change.mode.label)" }
        if !change.samePolicy(as: reviewed) { return "Waiting for the preview" }
        if !change.canConfirm { return "Type \(host) to confirm" }
        return nil
    }
    private var applyItems: [AMenuItem] {
        PermissionApply.options.map { o in AMenuItem(o.label, id: o.id) { change.apply = o.id } }
    }
    @ViewBuilder private var affects: some View {
        if let plan {
            let units = plan.affected_units ?? []
            Text(units.isEmpty ? "No running units" : units.joined(separator: ", ")).textStyle(.small).foregroundStyle(P.text2).lineLimit(2)
        } else if error != nil {
            Text("—").textStyle(.small).foregroundStyle(P.text3)
        } else {
            HStack(spacing: Space.x6) { ASpinner(size: 10, color: P.text3); Text("Checking…").textStyle(.small).foregroundStyle(P.text3) }
        }
    }
    @ViewBuilder private var undo: some View {
        if let p = store.permissions(host), let at = p.changed_at, Date().timeIntervalSince1970 - at < 86400,
           let previous = p.previous, let prev = PermissionMode(rawValue: previous) {
            VStack(alignment: .leading, spacing: Space.x2) {
                AButton("Undo · \(prev.label)", kind: .link, size: .sm, help: "Go back to \(prev.label)") { select(prev) }
                Text("changed \(Fmt.elapsed(since: at)) ago\(p.changed_by.map { " by \($0)" } ?? "")").textStyle(.caption).foregroundStyle(P.text3).lineLimit(1)
            }
        }
    }
    private func flagsText(_ mode: PermissionMode) -> String? {
        let lines = flags.keys.sorted().compactMap { rt -> String? in
            guard let f = flags[rt]?[mode.rawValue], !f.isEmpty else { return nil }
            return "\(rt): \(f.joined(separator: " "))"
        }
        return lines.isEmpty ? nil : lines.joined(separator: "\n")
    }
    private func select(_ mode: PermissionMode) {
        guard change.mode != mode else { return }
        change.mode = mode; change.typed = ""; change.apply = PermissionMode.apply(from: store.permissions(host)?.mode, to: mode)
    }

    private func load() async {
        change.previous = store.permissions(host)?.mode
        change.apply = PermissionMode.apply(from: store.permissions(host)?.mode, to: change.mode)
        let e = await store.cli.run(["host", "show", host])
        if e.succeeded { flags = e.data(as: HostShow.self)?.permissions?.flags ?? [:] } else { error = e; store.show(e, args: ["host", "show", host]) }
    }
    private func dryRun() async {
        let requested = change
        let id = UUID(); reviewID = id; reviewed = nil; plan = nil
        let e = await store.cli.run(requested.argv(dryRun: true))
        guard id == reviewID, change.samePolicy(as: requested) else { return }
        if e.succeeded, let result = e.data(as: PermissionPlan.self) {
            if let previous = result.from, previous != change.previous { change.previous = previous; change.typed = "" }
            plan = result; reviewed = requested; error = nil
        }
        else { error = e.succeeded ? .local("invalid_response", "Permission preview was missing; check again before saving.") : e }
        if let error { store.show(error, args: requested.argv(dryRun: true)) }
    }
    private func save() async {
        guard canSave, !busy else { return }
        busy = true
        let requested = change
        let previous = PermissionMode(rawValue: store.permissions(host)?.mode ?? "ask") ?? .ask
        let e = await store.action(requested.argv())
        busy = false
        let result = e.data(as: PermissionPlan.self)
        guard e.succeeded || (e.code == "partial" && result?.policy_stale == true) else { error = e; return }
        let pending = result?.policy_stale == true
        store.frames[host]?.permissions?.mode = requested.mode.rawValue
        store.frames[host]?.permissions?.policy_stale = pending
        if let index = store.inventory.firstIndex(where: { $0.id == host }) {
            store.inventory[index].permissions?.mode = requested.mode.rawValue
            store.inventory[index].permissions?.policy_stale = pending
        }
        let label = store.label(host)
        let restarts = result?.will_restart?.count ?? 0
        let summary = pending ? "Saved · \(label) applies it when reachable"
            : "\(label) · \(requested.mode.label) · \(restarts) restart \(PermissionApply.phrase(requested.apply))"
        var hints: [String] = []
        if let n = result?.unchanged?.count, n > 0 { hints.append("\(n) unchanged") }
        if let skipped = result?.skipped, !skipped.isEmpty { hints.append(skipped.map { "\($0.unit ?? "unit"): \($0.reason ?? "skipped")" }.joined(separator: " · ")) }
        let undo = {
            if previous.rank > requested.mode.rank { store.sheet = .permissionUndo(host, previous.rawValue) }
            else { store.perform(PermissionChange(host: host, mode: previous, apply: "idle").argv()) }
        }
        // Edit › Undo (⌘Z) and the toast's Undo share one action for 30 s (§8.2).
        ShellState.shared.permissionUndo = ("Undo permission change · \(label) back to \(previous.label)", Date().addingTimeInterval(30), { undo() })
        store.setToast(Toast(message: summary, hint: hints.isEmpty ? nil : hints.joined(separator: " · "), error: false, retry: {
            ShellState.shared.permissionUndo = nil; undo()
        }, retryLabel: "Undo"), duration: 30)
        dismiss()
    }
}

/// A radio row for the permission pickers (Permissions, Add machine): a grid of radio (16) | label (`body`, mode
/// glyph before it, info right after) with the description (`caption` `text2`) beneath at the label's edge. The
/// selected and hover pills fill exactly the form body's width; the label stays `text` (amber lives on the glyph).
struct SheetRadioRow<Mark: View>: View {
    let title: String
    var detail: String? = nil
    var info: String? = nil
    var code: String? = nil
    let selected: Bool
    @ViewBuilder var mark: Mark
    let action: () -> Void
    @Environment(\.isEnabled) private var enabled
    @State private var hover = false
    @FocusState private var focused: Bool

    init(_ title: String, detail: String? = nil, info: String? = nil, code: String? = nil, selected: Bool, @ViewBuilder mark: () -> Mark, action: @escaping () -> Void) {
        self.title = title; self.detail = detail; self.info = info; self.code = code; self.selected = selected; self.mark = mark(); self.action = action
    }

    var body: some View {
        HStack(alignment: .top, spacing: Space.x8) {
            ZStack {
                Circle().stroke(selected ? P.accent : P.borderStrong, lineWidth: 1.25)
                if selected { Circle().fill(P.accent).frame(width: 6, height: 6) }
            }.frame(width: 16, height: 16).frame(height: 18)
            VStack(alignment: .leading, spacing: Space.x2) {
                HStack(spacing: Space.x6) {
                    mark
                    Text(title).textStyle(.body).foregroundStyle(P.text).lineLimit(1)
                    if let info { Info(info, code: code, size: .sm) }
                }.frame(minHeight: 18)
                if let detail { Text(detail).textStyle(.caption).foregroundStyle(P.text2).lineLimit(2).fixedSize(horizontal: false, vertical: true) }
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, Space.x8).padding(.vertical, Space.x6).frame(minHeight: 36)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(selected ? P.selection : hover ? P.hover : .clear, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
        .contentShape(Rectangle())
        .onHover { hover = $0 }
        .onTapGesture { if enabled { action() } }
        .focusable().focused($focused).focusEffectDisabled().focusRing(focused)
        .onKeyPress(.space) { guard enabled else { return .ignored }; action(); return .handled }
        .accessibilityElement(children: .ignore)
        .opacity(enabled ? 1 : 0.4)
        .accessibilityAction { if enabled { action() } }
        .accessibilityLabel(title)
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
    }
}
