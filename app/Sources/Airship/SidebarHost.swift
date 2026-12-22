import SwiftUI
import AppKit

extension BriefError {
    var answered: Bool { code == "store_busy" }
}

struct HostTrouble: Equatable {
    let title: String
    var message: String? = nil
    var hint: String? = nil

    @MainActor static func of(_ host: String, _ store: AirshipStore) -> HostTrouble? {
        guard store.feedUp, let status = store.frames[host] else { return nil }
        if let error = status.error {
            let offline = status.reachable == false && !error.answered
            return HostTrouble(title: offline ? "Offline" : "Not reporting", message: error.message, hint: error.hint)
        }
        if status.reachable == false { return HostTrouble(title: "Offline") }
        return store.isStale(host) ? HostTrouble(title: "Not reporting") : nil
    }

    var sentence: String? {
        guard let message, let first = message.first else { return nil }
        return first.uppercased() + message.dropFirst()
    }
}

enum HostReport: Equatable {
    case reporting, stale, silent, trouble(HostTrouble)

    @MainActor static func of(_ host: String, _ store: AirshipStore) -> HostReport {
        if let trouble = HostTrouble.of(host, store) { return .trouble(trouble) }
        guard store.frames[host] != nil else { return .silent }
        return store.isStale(host) ? .stale : .reporting
    }

    var label: String {
        switch self {
        case .reporting: "reporting"
        case .stale: "stale"
        case .silent: "not reporting"
        case .trouble(let trouble): trouble.title.lowercased()
        }
    }

    var detail: String? {
        if case .trouble(let trouble) = self { return trouble.sentence }
        return nil
    }

    var color: Color {
        switch self {
        case .reporting: P.okFg
        case .stale: P.warnFg
        case .silent: P.text3
        case .trouble(let trouble): trouble.title == "Offline" ? P.badFg : P.warnFg
        }
    }
}

struct OmittedThreads: Equatable {
    let text: String
    let command: String

    static func of(_ host: String, _ status: HostStatus?) -> OmittedThreads? {
        let lanes = LaneRoll([(host, status)]).omitted.values.reduce(0, +)
        let count = (status?.stopped_omitted ?? 0) - lanes
        guard count > 0 else { return nil }
        return OmittedThreads(text: "\(count) older stopped \(count == 1 ? "thread" : "threads") hidden",
                              command: "airship " + Shell.join(["lane", "reap", "--host", host]))
    }
}

struct HostTroubleButton: View {
    @Environment(AirshipStore.self) private var store
    let host: String
    let trouble: HostTrouble
    @State private var open = false
    @State private var hover = false

    var body: some View {
        Button { open.toggle() } label: {
            HStack(spacing: 4) {
                Image(systemName: "exclamationmark.triangle").font(.appSystem(size: 9, weight: .medium)).foregroundStyle(P.warnFg)
                Text(trouble.title).font(.appSystem(size: 11)).foregroundStyle(hover || open ? P.text2 : P.text3).lineLimit(1).fixedSize()
            }
            .frame(height: Space.scaled(20)).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hover = $0 }
        .help([trouble.sentence, "Click for details and Recheck"].compactMap { $0 }.joined(separator: "\n"))
        .accessibilityLabel(store.label(host) + " " + trouble.title.lowercased())
        .popover(isPresented: $open, arrowEdge: .trailing) { details }
    }

    private var details: some View {
        let label = store.label(host)
        let seen = store.lastSeen[host].map { Date().timeIntervalSince($0) } ?? 0
        let cached = !(store.frames[host]?.units ?? []).isEmpty
        return VStack(alignment: .leading, spacing: Space.x8) {
            Text(label + (trouble.title == "Offline" ? " is offline" : " is not reporting")).textStyle(.heading).foregroundStyle(P.text)
            if let sentence = trouble.sentence {
                Text(sentence).textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            }
            if let hint = trouble.hint {
                Text(hint).textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
            }
            if seen >= 60 || cached {
                Text([seen >= 60 ? "Last report " + Fmt.elapsed(since: store.lastSeen[host]?.timeIntervalSince1970) + " ago" : nil,
                      cached ? "Threads show their last known state" : nil].compactMap { $0 }.joined(separator: " · "))
                    .textStyle(.caption).foregroundStyle(P.text3).fixedSize(horizontal: false, vertical: true)
            }
            HStack(spacing: Space.x8) {
                AButton("Recheck", kind: .secondary, size: .sm, help: "Ask " + label + " for its status again") { open = false; store.recoverConnection(host) }
                AButton("Copy diagnostics command", kind: .quiet, size: .sm) { copyText("airship " + Shell.join(CLIArgs.full(["status"], host: host))) }
            }
            .padding(.top, Space.x2)
        }
        .padding(14)
        .frame(width: 300, alignment: .leading)
        .foregroundStyle(P.text).modifier(APopoverChrome())
    }
}

struct SidebarHostHeader: View {
    @Environment(AirshipStore.self) private var store
    let host: String
    var trouble: HostTrouble? = nil
    @State private var hover = false
    @FocusState private var newFocused: Bool

    var body: some View {
        let label = store.label(host)
        let status = store.frames[host]
        let empty = trouble != nil && (status?.units ?? []).isEmpty && (status?.other ?? []).isEmpty
        HStack(spacing: 6) {
            Text(label).font(.appSystem(size: 11, weight: .semibold)).foregroundStyle(trouble == nil ? P.text2 : P.text3).lineLimit(1).truncationMode(.tail).layoutPriority(1)
            if let trouble {
                HostTroubleButton(host: host, trouble: trouble).layoutPriority(2)
            } else {
                HostModeIndicator(mode: store.permissions(host)?.mode, note: staleNote).layoutPriority(2)
            }
            Spacer(minLength: 0)
            AIconButton(.plus, size: .sm, tint: P.text3, help: "New thread on " + label) { store.beginNew(host: host) }
                .focused($newFocused)
                .opacity(hover || newFocused ? 1 : 0)
                .animation(Motion.hover, value: hover || newFocused)
            if !empty {
                SidebarDisclosure(open: !ShellState.shared.collapsedHosts.contains(host), label: label) {
                    if !ShellState.shared.collapsedHosts.insert(host).inserted { ShellState.shared.collapsedHosts.remove(host) }
                }
            }
        }
        .textCase(nil).frame(minHeight: Space.scaled(28))
        .help(tooltip)
        .contentShape(Rectangle())
        .onHover { hover = $0 }
        .contextMenu { PanelMenuItems(items: HostMenu.items(host, store)) }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("\(label), \(trouble?.title ?? PermissionMark.label(store.permissions(host)?.mode))")
    }

    private var tooltip: String {
        let status = store.frames[host]
        var lines = [store.label(host) + (store.label(host) != host ? " (\(host))" : "") + (store.inventory.first { $0.id == host }?.isLocal == true ? " · this Mac" : "")]
        lines.append("Permissions: \(PermissionMark.label(store.permissions(host)?.mode))")
        if let free = status?.metrics?.memoryFreePercent { lines.append("\(Int(free.rounded()))% memory free") }
        if let c = status?.capacity, let slots = c.slots {
            lines.append("\(c.used ?? 0) of \(slots) slots" + ((c.heavy_slots ?? 0) > 0 ? " · heavy \(c.heavy_used ?? 0) of \(c.heavy_slots ?? 0)" : ""))
        }
        if let trouble { lines.append(trouble.sentence ?? trouble.title) }
        return lines.joined(separator: "\n")
    }

    private var staleNote: String? {
        let p = store.permissions(host)
        if p?.policy_stale == true { return "\(store.label(host)) hasn't received the change yet (unreachable)" }
        if let d = p?.degraded, !d.isEmpty { return d.map { "\($0.key): \($0.value)" }.sorted().joined(separator: "\n") }
        return nil
    }
}

struct HostModeIndicator: View {
    let mode: String?
    var note: String? = nil

    var body: some View {
        if mode == "auto" || mode == "unattended" {
            HStack(spacing: 4) {
                if mode == "unattended" || note != nil { ADot(color: P.warnDot, size: 4) }
                Text(PermissionMark.label(mode))
                    .font(.appSystem(size: 11, weight: .regular))
                    .foregroundStyle(P.text3)
                    .lineLimit(1).fixedSize()
            }
            .help(note ?? "Permissions: \(PermissionMark.label(mode))")
        } else if let note {
            ADot(color: P.warnDot, size: 4).help(note)
        }
    }
}

@MainActor enum HostMenu {
    static func items(_ host: String, _ store: AirshipStore) -> [AMenuItem] {
        [AMenuItem("New Thread Here") { store.beginNew(host: host) },
         AMenuItem("Rename…") { store.sheet = .renameHost(host) },
         AMenuItem("Permissions…", key: Shortcuts.key(.permissions)) { store.sheet = .permissions(host) },
         AMenuItem("Defaults…", key: Shortcuts.key(.hostModels)) { store.settingsModelHost = host; store.settingsTab = "Defaults"; store.settingsOpen = true },
         AMenuItem("Doctor", key: Shortcuts.key(.doctor)) { Task { let e = await store.action(["doctor"], host: host); store.sheet = .checks(e.data(as: CheckReport.self)?.checks ?? []) } },
         AMenuItem("Reap Finished Lanes", key: Shortcuts.key(.reap)) { store.perform(["reap"], host: host) },
         AMenuItem("Evacuate…", key: Shortcuts.key(.evacuate), separatorBefore: true) { store.sheet = .evacuate(host) },
         AMenuItem("Remove Host…", destructive: true, disabledReason: store.inventory.first(where: { $0.id == host })?.isLocal == true ? "This Mac cannot be removed" : nil) { store.sheet = .removeHost(host) }]
    }
}
