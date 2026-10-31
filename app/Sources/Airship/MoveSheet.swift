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
    @State private var errorArgs: [String]?
    @State private var recheckID = UUID()
    init(pending: PendingMove, workspace: String? = nil) {
        _state = State(initialValue: MoveSheetState(pending: pending, workspace: workspace ?? "", customWorkspace: workspace != nil))
    }

    var body: some View {
        let to = state.pending.to, from = state.pending.source.host
        ASheet("Move \(state.pending.source.name)",
               width: .wide, busy: busy, onCancel: { dismiss() }) {
            Group {
                AFormRow("Destination machine") {
                    APopup(value: store.label(to), items: destinations.map { host in
                        AMenuItem(store.label(host), id: host) {
                            guard host != state.pending.to else { return }
                            state.pending.to = host; state.workspace = ""; state.customWorkspace = false; state.leave = []
                            invalidate()
                        }
                    }, selected: to)
                }
                AFormRow("Checkout", info: "Airship copies the session into its own checkout. Existing nonempty folders are never replaced.") {
                    APopup(value: state.customWorkspace ? "New checkout folder" : "Managed checkout", items: [
                        AMenuItem("Managed checkout", id: "managed") { state.workspace = ""; state.customWorkspace = false; invalidate() },
                        AMenuItem("New checkout folder", id: "custom") { state.customWorkspace = true; state.workspace = "~/Airship/" + state.pending.source.name; invalidate() }
                    ], selected: state.customWorkspace ? "custom" : "managed")
                }
                if state.customWorkspace {
                    AFormRow("Folder on \(store.label(to))") {
                        AField(text: Binding(get: { state.workspace }, set: { state.workspace = $0; invalidate() }), placeholder: "~/Airship/session", mono: true, onSubmit: { Task { await check() } })
                    }
                    if let failed = pathFailure { checkFailure(failed) }
                    Text("Choose an empty folder or a new path under your home or temporary folder. Missing folders are created when the move starts. Folder checks run on \(store.label(to)).")
                        .textStyle(.caption).foregroundStyle(P.text3).fixedSize(horizontal: false, vertical: true)
                } else {
                    Text("Airship creates a separate checkout on \(store.label(to)). Your existing working folders stay intact.")
                        .textStyle(.caption).foregroundStyle(P.text3).fixedSize(horizontal: false, vertical: true)
                }
                if let lands = state.report?.plan?.workspace?.lands_at {
                    Text(lands).textStyle(.mono).foregroundStyle(P.text2).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                }
                AFormRow("When", info: "At next idle waits for the current turn to finish; nothing is lost. Now interrupts and re-runs the current turn.") {
                    ASegmented([ASegment("idle", "At next idle"), ASegment("now", "Now")], selection: Binding(get: { state.when }, set: { state.when = $0; invalidate() }), size: .sm)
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
                if error == nil, let failed = state.report?.checks?.first(where: { $0.grade == "fail" && !(state.customWorkspace && $0.id == "dest.path") && !($0.leavable == true && state.leave.contains($0.id ?? "")) }) {
                    checkFailure(failed)
                }
                if let error {
                    ErrorBlock(message: error.error?.message ?? "Preflight failed", hint: error.error?.hint,
                               command: "airship " + Shell.join(CLIArgs.full(errorArgs ?? checkArgs, host: nil)), retry: { Task { await check() } }, retryLabel: "Check again")
                }
            }
            .disabled(busy)
        } footer: {
            ASheetActions(primary: state.afterBlockers ? "Move after it finishes" : "Move",
                          disabled: checking || busy || !state.checked || !state.canMove, loading: busy, disabledReason: disabledReason,
                          leading: { AButton("Check again", kind: .quiet, key: Shortcuts.key(.sheetCheckAgain), loading: checking) { Task { await check() } }.chord(Shortcuts.key(.sheetCheckAgain)).padding(.leading, -Space.x12) },
                          onCancel: { dismiss() }, onPrimary: { Task { await move() } })
        }
        .background { ShortcutKey("1") { if !busy { state.when = "idle"; invalidate() } }; ShortcutKey("2") { if !busy { state.when = "now"; invalidate() } } }
        .task(id: recheckID) { await check() }
        .sheet(isPresented: $permissionsOpen, onDismiss: { Task { await check() } }) { PermissionsSheet(host: to, mode: store.permissions(to)?.mode).environment(store) }
    }

    private var pathFailure: Check? { state.report?.checks?.first { $0.id == "dest.path" && $0.grade == "fail" } }
    private func checkFailure(_ failed: Check) -> some View {
        ErrorBlock(message: failed.detail ?? failed.heading, hint: failed.remedy,
                   command: "airship " + Shell.join(CLIArgs.full(checkArgs, host: nil)), retry: { Task { await check() } }, retryLabel: "Check again")
    }
    private var destinations: [String] { Array(Set(store.hosts + [state.pending.to, state.pending.source.host])).sorted() }
    private var checkArgs: [String] { state.request.arguments(check: true) }
    private func invalidate() { state.invalidate(); error = nil; errorArgs = nil; checking = true; recheckID = UUID() }
    private var disabledReason: String? {
        if checking { return "Checking the destination" }
        if error != nil { return "Check again before moving" }
        if !state.checked { return "Check the current destination and folder" }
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
        let leavable = (state.report?.checks ?? []).filter { ($0.grade == "fail" || state.leave.contains($0.id ?? "")) && $0.leavable == true && $0.id != nil }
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
                    ACheck("Leave behind · \(c.heading)", isOn: Binding(get: { state.leave.contains(id) }, set: { if $0 { state.leave.insert(id) } else { state.leave.remove(id) }; invalidate() }), info: c.detail ?? c.remedy)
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
        checking = true; error = nil; errorArgs = nil
        let request = state.request
        let id = state.beginCheck()
        let args = request.arguments(check: true)
        let e = await store.cli.run(args)
        guard state.accepts(id, request: request), !Task.isCancelled else { return }
        checking = false
        if e.succeeded, let report = e.data(as: MoveReport.self), report.verdict != nil {
            state.completeCheck(id, request: request, report: report)
        } else if e.succeeded {
            error = .local("version_skew", "The destination returned an incomplete move check", hint: "Check again or update the destination service")
            errorArgs = args
        } else {
            error = e; errorArgs = args
        }
    }
    private func move() async {
        guard !checking, !busy, state.checked, state.canMove else { return }
        busy = true
        let args = state.argv()
        let e = await store.action(args)
        busy = false
        if e.succeeded { dismiss() } else { state.invalidate(); error = e; errorArgs = args }
    }
}
