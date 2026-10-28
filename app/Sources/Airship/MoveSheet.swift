import SwiftUI
import AppKit

// MARK: Move sheet

/// Move (`wide`, ⇧⌘M or drop): When, permissions on the destination, CARRIES · LEAVES · PLAN, the checks,
/// Cancel · Check again ⌘R · Move ⌘⏎.
struct MoveSheet: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.dismiss) var dismiss
    @State private var state: MoveSheetState
    @State private var checking = true
    @State private var busy = false
    @State private var permissionsOpen = false
    @State private var error: Envelope?
    @State private var checkID = UUID()
    @State private var checkedWhen: String?
    init(pending: PendingMove) { _state = State(initialValue: MoveSheetState(pending: pending)) }

    var body: some View {
        let to = state.pending.to, from = state.pending.source.host
        let lands = state.report?.plan?.workspace?.lands_at
        ASheet("Move \(state.pending.source.name) → \(store.label(to))",
               subtitle: checking && state.report == nil ? "Checking…" : "\(from) → \(to)\(lands.map { " · \($0)" } ?? "")",
               width: .wide, busy: busy, onCancel: { dismiss() }) {
            Group {
                AFormRow("When", info: "At next idle waits for the current turn to finish; nothing is lost. Now interrupts and re-runs the current turn.") {
                    ASegmented([ASegment("idle", "At next idle"), ASegment("now", "Now")], selection: $state.when, size: .sm)
                }
                AFormRow("Permissions on \(store.label(to))") {
                    PermissionBadge(host: to, permissions: store.permissions(to)) { permissionsOpen = true }
                }
                if let perms = state.report?.plan?.permissions, perms.source != perms.dest {
                    let src = PermissionMode(rawValue: perms.source ?? ""), dst = PermissionMode(rawValue: perms.dest ?? "")
                    ANote(tone: .warn, text: "\(src?.label ?? "Unknown") on \(from) · \(dst?.label ?? "unknown") on \(to)",
                          info: "\(dst?.explanation ?? "Review destination permissions"). What can go wrong: \(dst?.risk ?? "")")
                }
                if checking, state.report == nil {
                    LoadingBlock(inset: false)
                } else if let p = state.report?.plan {
                    carries(p)
                    leaves(p)
                    plan(p)
                }
                if let checks = state.report?.checks, !checks.isEmpty {
                    ABlockLabel("Checks")
                    CheckList(checks: checks)
                }
                if let error {
                    ErrorBlock(message: error.error?.message ?? "Preflight failed", hint: error.error?.hint,
                               command: "airship " + Shell.join(CLIArgs.full(checkArgs, host: nil)), retry: { Task { await check() } }, retryLabel: "Check again")
                }
            }
            .disabled(busy)
        } footer: {
            ASheetActions(primary: state.afterBlockers ? "Move after it finishes" : "Move",
                          disabled: checking || busy || checkedWhen != state.when || !state.canMove, loading: busy, disabledReason: disabledReason,
                          leading: { AButton("Check again", kind: .quiet, key: Shortcuts.key(.sheetCheckAgain), loading: checking && state.report != nil) { Task { await check() } }.chord(Shortcuts.key(.sheetCheckAgain)).padding(.leading, -Space.x12) },
                          onCancel: { dismiss() }, onPrimary: { Task { await move() } })
        }
        .background { ShortcutKey("1") { state.when = "idle" }; ShortcutKey("2") { state.when = "now" } }
        .task(id: state.when) { await check() }
        .sheet(isPresented: $permissionsOpen, onDismiss: { Task { await check() } }) { PermissionsSheet(host: to, mode: store.permissions(to)?.mode).environment(store) }
    }

    private var checkArgs: [String] { ["move", "check", state.pending.source.target, "--to", state.pending.to, "--when", state.when] }
    private var disabledReason: String? {
        if checking { return "Checking the destination" }
        if error != nil { return "Preflight failed" }
        if !state.canMove { return "A check failed · leave the item behind or fix it" }
        return nil
    }

    @ViewBuilder private func carries(_ p: MovePlan) -> some View {
        if let c = p.workspace?.carry {
            VStack(alignment: .leading, spacing: Space.x6) {
                ABlockLabel("Carries", info: "Commits and working-tree changes copied to the destination. Ignored files travel only when listed here.")
                Text("\(c.commits ?? 0) commits · \(c.staged ?? 0) staged · \(c.unstaged ?? 0) unstaged · \(c.untracked ?? 0) untracked · \(c.ignored ?? 0) ignored · \(String(format: "%.1f", c.mb ?? 0)) MB")
                    .textStyle(.body).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
                if let examples = c.ignored_examples, !examples.isEmpty {
                    Text(examples.joined(separator: ", ")).textStyle(.body).foregroundStyle(P.text2).lineLimit(2).truncationMode(.middle)
                }
            }
        }
    }
    @ViewBuilder private func leaves(_ p: MovePlan) -> some View {
        let items = (p.workspace?.not_carried ?? []) + (p.workspace?.left_behind ?? [])
        let leavable = (state.report?.checks ?? []).filter { $0.grade == "fail" && $0.leavable == true && $0.id != nil }
        if !items.isEmpty || !leavable.isEmpty {
            VStack(alignment: .leading, spacing: Space.x6) {
                ABlockLabel("Leaves", info: "Stays on the source. Rebuilt or re-fetched artefacts are recreated on the destination.")
                ForEach(Array(items.enumerated()), id: \.offset) { _, item in
                    HStack(spacing: Space.x6) {
                        Text(item.path ?? "").textStyle(.body).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle)
                        if let why = item.why { Text("· \(why)").textStyle(.body).foregroundStyle(P.text2).lineLimit(1) }
                    }
                }
                ForEach(leavable, id: \.id) { c in
                    let id = c.id ?? ""
                    ACheck("Leave behind · \(c.heading)", isOn: Binding(get: { state.leave.contains(id) }, set: { if $0 { state.leave.insert(id) } else { state.leave.remove(id) } }), info: c.detail ?? c.remedy)
                }
            }
        }
    }
    @ViewBuilder private func plan(_ p: MovePlan) -> some View {
        VStack(alignment: .leading, spacing: Space.x6) {
            ABlockLabel("Plan", info: "How the session resumes on the destination, what is installed first and what stops on the source.")
            let parts = planSummary(p)
            Text(parts.joined(separator: " · ")).textStyle(.body).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
            if p.model?.changed == true || !(p.stops ?? []).isEmpty {
                AFlow {
                    if p.model?.changed == true { AChip("model changes", tone: .info, hint: "The model changes on the destination") }
                    ForEach(p.stops ?? [], id: \.self) { AChip("stops · \($0)", tone: .warn, hint: "Stopped on the source") }
                }
            }
        }
    }

    private func planSummary(_ p: MovePlan) -> [String] {
        var parts: [String] = [p.session?.strategy ?? "resume"]
        if let repo = p.workspace?.repo, !repo.isEmpty { parts.append(repo) }
        parts.append(String(format: "%.1f MB history", p.workspace?.history_mb ?? 0))
        if let model = p.model?.value, !model.isEmpty { parts.append("model " + model) }
        for dep in p.deps ?? [] { parts.append("installs " + dep) }
        let secs = p.estimated_seconds ?? 0
        if secs > 0 { parts.append(secs / 60 > 0 ? "~\(secs / 60) min" : "~\(secs) s") }
        return parts
    }

    private func check() async {
        checking = true; checkedWhen = nil
        let id = UUID(); checkID = id
        let when = state.when
        let args = checkArgs
        let e = await store.cli.run(args)
        guard checkID == id, state.when == when else { return }
        checking = false
        if e.succeeded { state.report = e.data(as: MoveReport.self); checkedWhen = when; error = nil } else { error = e; state.report = nil; store.show(e, args: args) }
    }
    private func move() async {
        guard !checking, !busy, checkedWhen == state.when, state.canMove else { return }
        busy = true
        let e = await store.action(state.argv())
        busy = false
        if e.succeeded { dismiss() } else { error = e }
    }
}
