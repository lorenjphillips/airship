import SwiftUI
import AppKit

struct HostsSettings: View {
    @Environment(AirshipStore.self) var store
    @State private var removing: InventoryHost?
    @State private var doctorBusy: String?
    var body: some View {
        let hosts = store.inventory.filter { $0.id != nil }
        VStack(alignment: .leading, spacing: Space.x16) {
            if hosts.isEmpty {
                EmptyBlock(title: "No machines", detail: "Add a machine over SSH; Airship deploys itself there.",
                           actions: [AEmptyAction("Add…", key: Shortcuts.key(.addHost)) { store.sheet = .addHost }], inset: false)
            } else {
                VStack(spacing: 0) {
                    HStack(spacing: Space.x8) {
                        header("Host").frame(maxWidth: .infinity, alignment: .leading)
                        header("SSH").frame(width: HostColumns.ssh, alignment: .leading)
                        header("Permissions").frame(width: HostColumns.permissions, alignment: .leading)
                        header("Status").frame(width: HostColumns.status, alignment: .leading)
                        header("Version").frame(width: HostColumns.version, alignment: .leading)
                        Color.clear.frame(width: 22, height: 1)
                    }
                    .padding(.horizontal, Space.x4)
                    .frame(height: Space.groupH)
                    Hairline()
                    ForEach(hosts, id: \.id) { h in
                        HostTableRow(host: h, doctorBusy: doctorBusy == h.id, onRemove: { removing = h }, onDoctor: { Task { await doctor(h.id ?? "") } })
                        Hairline()
                    }
                }
                ForEach(hosts, id: \.id) { host in
                    VStack(alignment: .leading, spacing: Space.x8) {
                        Text(store.label(host.id ?? "local")).textStyle(.heading)
                        HostSlotsRow(host: host)
                        HostRuntimeSignIns(host: host.id ?? "local")
                    }
                }
                AButton("Add…", kind: .secondary, key: Shortcuts.key(.addHost), help: "Add a machine") { store.sheet = .addHost }
            }
        }
        .sheet(item: $removing) { RemoveHostSheet(host: $0).environment(store) }
    }
    private func header(_ text: String) -> some View { Text(text).textStyle(.micro).foregroundStyle(P.text3).lineLimit(1) }
    private func doctor(_ id: String) async {
        doctorBusy = id
        let e = await store.action(["doctor"], host: id)
        doctorBusy = nil
        store.sheet = .checks(e.data(as: CheckReport.self)?.checks ?? [])
    }
}

private enum HostColumns {
    static let ssh: CGFloat = 68, permissions: CGFloat = 100, status: CGFloat = 80, version: CGFloat = 52
}

private struct HostTableRow: View {
    @Environment(AirshipStore.self) var store
    let host: InventoryHost
    let doctorBusy: Bool
    let onRemove: () -> Void
    let onDoctor: () -> Void
    @State private var hover = false
    @State private var menuOpen = false
    var body: some View {
        let id = host.id ?? ""
        let frame = store.frames[id]
        let status: (String, Color) = frame?.reachable == false ? ("unreachable", P.badFg) : frame == nil || frame?.error != nil ? ("not reporting", P.text3) : store.isStale(id) ? ("stale", P.warnFg) : ("reporting", P.okFg)
        HStack(spacing: Space.x8) {
            HStack(spacing: Space.x6) {
                Text(store.label(id)).textStyle(.bodyMedium).foregroundStyle(P.text).lineLimit(1).truncationMode(.tail).layoutPriority(1)
                    .help(HostNames.qualified(id, label: store.label(id)))
                if host.isLocal { AChip("this Mac") }
            }.frame(maxWidth: .infinity, alignment: .leading)
            Text(host.ssh ?? "—").textStyle(host.ssh == nil ? .caption : .mono).foregroundStyle(host.ssh == nil ? P.text3 : P.text2).lineLimit(1).truncationMode(.middle).frame(width: HostColumns.ssh, alignment: .leading)
            PermissionBadge(host: id, permissions: store.permissions(id)) { store.sheet = .permissions(id) }.frame(width: HostColumns.permissions, alignment: .leading)
            HStack(spacing: Space.x6) {
                if frame?.reachable == false || (frame != nil && store.isStale(id)) {
                    Circle().stroke(status.1, style: StrokeStyle(lineWidth: 1.25, dash: [2, 2])).frame(width: 6, height: 6)
                } else { ADot(color: frame == nil ? P.text4 : P.okDot, size: 6) }
                Text(status.0).textStyle(.caption).foregroundStyle(status.1).lineLimit(1)
            }.frame(width: HostColumns.status, alignment: .leading)
            Text(frame?.version ?? "—").textStyle(.caption).foregroundStyle(P.text3).lineLimit(1).frame(width: HostColumns.version, alignment: .leading)
            AIconButton(.more, help: "More") { menuOpen.toggle() }
                .opacity(hover || menuOpen ? 1 : 0)
                .popover(isPresented: $menuOpen, arrowEdge: .bottom) { AMenu(items: items) { menuOpen = false } }
        }
        .frame(height: Space.rowH1)
        .padding(.horizontal, Space.x4)
        .background(hover ? P.hover : .clear, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
        .contentShape(Rectangle())
        .onHover { hover = $0 }
        .animation(Motion.hover, value: hover)
        .contextMenu { PanelMenuItems(items: items) }
        .accessibilityElement(children: .combine)
    }
    private var items: [AMenuItem] {
        let id = host.id ?? ""
        return [
            AMenuItem("Rename…") { store.sheet = .renameHost(id) },
            AMenuItem("Permissions…", key: Shortcuts.key(.permissions)) { store.sheet = .permissions(id) },
            AMenuItem("Update", disabledReason: host.isLocal ? "This Mac runs the app's own CLI" : nil) { store.perform(["host", "deploy", id]) },
            AMenuItem("Doctor", key: Shortcuts.key(.doctor), disabledReason: doctorBusy ? "Running…" : nil, action: onDoctor),
            AMenuItem("Remove…", destructive: true, disabledReason: host.isLocal ? "This Mac cannot be removed" : nil, separatorBefore: true, action: onRemove),
        ]
    }
}

struct HostSlotsRow: View {
    static let range: ClosedRange<Double> = 1...64
    @Environment(AirshipStore.self) var store
    let host: InventoryHost
    @State private var value: Double = 0
    @State private var failure: Envelope?
    var body: some View {
        let id = host.id ?? ""
        let used = store.frames[id]?.capacity?.used
        VStack(alignment: .leading, spacing: Space.x6) {
            ASettingsRow("Sessions at once", info: "Every running orchestrator, agent and lane takes one slot, even while idle. New sessions fail when all slots are in use.") {
                HStack(spacing: Space.x8) {
                    AStepper(value: $value, range: Self.range)
                    if let used { Text("\(used) in use").textStyle(.caption).foregroundStyle(P.text3) }
                }
            }
            if let failure {
                ErrorBlock(message: failure.error?.message ?? "Could not change the limit", hint: failure.error?.hint,
                           command: "airship " + Shell.join(CLIArgs.full(command(Int(value)), host: nil)))
            }
        }
        .onAppear { value = Double(configured ?? 2) }
        .onChange(of: configured) { _, slots in if let slots { value = Double(slots) } }
        .task(id: value) {
            let next = Int(value)
            guard next > 0, next != configured, !store.mock else { return }
            do { try await Task.sleep(for: .milliseconds(600)) } catch { return }
            let e = await store.cli.run(command(next))
            failure = e.succeeded ? nil : e
            if e.succeeded { await store.reloadInventory(); store.refresh() }
        }
    }
    private var configured: Int? { host.slots ?? store.frames[host.id ?? ""]?.capacity?.slots }
    private func command(_ slots: Int) -> [String] { ["host", "set", host.id ?? "", "--slots", String(slots)] }
}

struct RemoveHostSheet: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.dismiss) var dismiss
    let host: InventoryHost
    var body: some View {
        let id = host.id ?? ""
        ASheet("Remove \(store.label(id))?", width: .narrow, onCancel: { dismiss() }) {
            Text("Stops showing \(id) · units keep running").textStyle(.small).foregroundStyle(P.text)
        } footer: {
            ASheetActions(primary: "Remove", primaryKind: .destructiveFilled, disabled: host.isLocal, disabledReason: "This Mac cannot be removed", onCancel: { dismiss() }) {
                store.perform(["host", "rm", id, "--force"]); dismiss()
            }
        }
    }
}

struct RenameHostSheet: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.dismiss) var dismiss
    let host: String
    @State private var text = ""
    @State private var busy = false
    @State private var failure: HostRenameFailure?
    var body: some View {
        let current = store.label(host)
        ASheet("Rename \(current)", subtitle: host, width: .narrow, busy: busy, onCancel: { dismiss() }) {
            AField("Name", text: $text, placeholder: host, error: HostNames.problem(text), selectAllOnFocus: true, autofocus: true, onSubmit: submit)
            Text("Shown wherever this machine appears. Commands keep using \(host).").textStyle(.caption).foregroundStyle(P.text3).fixedSize(horizontal: false, vertical: true)
            if let failure { ErrorBlock(message: failure.message, hint: failure.hint, command: failure.command) }
        } footer: {
            AButton("Use host id", kind: .quiet, help: "Show \(host) again") { run("") }.disabled(busy || current == host)
            ASheetActions(primary: "Rename", disabled: blocked(text, current: current) != nil || busy, loading: busy, disabledReason: blocked(text, current: current), onCancel: { dismiss() }, onPrimary: submit)
        }
        .onAppear { text = current }
    }
    private func blocked(_ typed: String, current: String) -> String? {
        let name = typed.trimmingCharacters(in: .whitespacesAndNewlines)
        if name.isEmpty { return "Type the new name" }
        if name == current { return "Same name" }
        return HostNames.problem(typed)
    }
    private func submit() {
        if blocked(text, current: store.label(host)) == nil { run(text) }
    }
    private func run(_ typed: String) {
        guard !busy else { return }
        busy = true; failure = nil
        Task {
            let e = await store.renameHost(host, to: typed)
            busy = false
            if e.succeeded { dismiss() } else { failure = HostNames.failure(e, id: host, typed: typed) }
        }
    }
}

extension AirshipStore {
    func renameHost(_ id: String, to typed: String) async -> Envelope {
        let args = HostNames.arguments(id, typed: typed)
        if mock {
            let name = args.last?.isEmpty == false ? args.last : id
            if let index = inventory.firstIndex(where: { $0.id == id }) { inventory[index].label = name }
            frames[id]?.label = name
            return .success()
        }
        let e = await cli.run(args)
        if e.succeeded { await reloadInventory(); refresh() }
        return e
    }
}
