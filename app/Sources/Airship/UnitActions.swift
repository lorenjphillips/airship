import SwiftUI

struct LaneStop: Equatable {
    let host: String
    let unit: Unit
    let closing: Bool
    let running: Int?
    let unreachable: [String]

    init(host: String, unit: Unit, closing: Bool, details: JSONValue?) {
        self.host = host; self.unit = unit; self.closing = closing
        running = details?["running_lanes"]?.number.map { Int($0) }
        unreachable = (details?["unreachable_hosts"]?.array ?? []).compactMap(\.string)
    }
    static func count(_ lanes: Int) -> String { "\(lanes) \(lanes == 1 ? "lane" : "lanes")" }
    var verb: String { closing ? "Close" : "Stop" }
    var title: String { "\(verb) \(unit.visibleTitle)?" }
    var warning: String { "This also stops " + (running.map { "\($0) running \($0 == 1 ? "lane" : "lanes")" } ?? "its running lanes") }
    func message(label: (String) -> String) -> String {
        guard !unreachable.isEmpty else { return warning + "." }
        return warning + ". " + unreachable.map(label).joined(separator: ", ") + " did not answer, so lanes there are not counted."
    }
    @MainActor func confirm(_ store: AirshipStore) async {
        await UnitActions.run(host, unit, store, closing: closing, withLanes: true)
    }
}

struct LaneStopSheet: View {
    @Environment(AirshipStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    let stop: LaneStop
    var body: some View {
        ASheet(stop.title, subtitle: store.label(stop.host), width: .narrow, onCancel: { dismiss() }) {
            Text(stop.message(label: store.label)).textStyle(.small).foregroundStyle(P.text).fixedSize(horizontal: false, vertical: true)
        } footer: {
            ASheetActions(primary: stop.verb, primaryKind: .destructiveFilled, onCancel: { dismiss() }) {
                dismiss()
                Task { await stop.confirm(store) }
            }
        }
    }
}

struct LaneCount: View {
    @Environment(AirshipStore.self) private var store
    let host: String
    let lanes: LaneSummary

    var body: some View {
        if lanes.finished.isEmpty && lanes.omitted == 0 { label }
        else {
            Menu { PanelMenuItems(items: items) } label: { label }
                .menuStyle(.button).buttonStyle(.plain).menuIndicator(.hidden).fixedSize()
                .help(lanes.detail + ". Click to see finished lanes.")
                .accessibilityLabel(lanes.label + ", " + lanes.detail)
        }
    }
    private var label: some View {
        Text(lanes.label).font(.appSystem(size: 11)).monospacedDigit().foregroundStyle(P.text3).lineLimit(1).fixedSize()
    }
    var items: [AMenuItem] {
        var items = lanes.finished.enumerated().map { index, lane in
            AMenuItem(lane.unit.visibleTitle + " · " + ActivityInfo(lane.unit.activity, reason: nil, since: nil).activity.title, id: lane.key,
                      sectionTitle: index == 0 ? "Finished Lanes" : nil) {
                ShellState.shared.activate(RowID.unit(host: lane.host, name: lane.unit.displayName).key, store)
            }
        }
        if lanes.omitted > 0 {
            items.append(AMenuItem("Copy Command to List \(lanes.omitted) Older", id: "older", separatorBefore: true) { copyText("airship lane ls --all") })
        }
        return items
    }
}

extension AirshipStore {
    func announceFinishedOrchestrators(now: Date) {
        let rows = hosts.flatMap { host in SidebarTree.tree(host, self).orchestrators.map { (host: host, label: label(host), unit: $0.0.unit, running: $0.1) } }
        notifier.orchestrators(rows, now: now) { [weak self] host, unit in self?.focus(host: host, unit: unit) }
    }
}

@MainActor enum UnitActions {
    static func stop(_ host: String, _ unit: Unit, _ s: AirshipStore) {
        Task { await run(host, unit, s, closing: false) }
    }
    static func close(_ host: String, _ unit: Unit, _ s: AirshipStore) {
        Task { await run(host, unit, s, closing: true) }
    }
    static func asksAboutLanes(_ result: Envelope, _ args: [String]) -> Bool {
        ["stop", "close"].contains(args.first ?? "") && result.code == "confirmation_required" && !args.contains("--with-lanes")
    }
    static func run(_ host: String, _ unit: Unit, _ s: AirshipStore, closing: Bool, withLanes: Bool = false) async {
        let name = unit.displayName
        let selection = s.terminal.map { s.chat.projectionIdentity($0, store: s) }
        let generation = s.termGeneration
        let args = [closing ? "close" : "stop", unit.commandTarget] + (withLanes ? ["--with-lanes"] : [])
        let result = await s.action(args, host: host, silent: true)
        if asksAboutLanes(result, args) {
            s.sheet = .laneStop(LaneStop(host: host, unit: unit, closing: closing, details: result.error?.details))
            return
        }
        guard result.succeeded else { return }
        let stopped = result.data?["stopped_lanes"]?.array?.count ?? 0, left = result.data?["left_lanes"]?.array?.count ?? 0
        let subject = name + (stopped > 0 ? " and \(LaneStop.count(stopped))" : "")
        let remaining = left > 0 ? "\(LaneStop.count(left)) still running" : nil
        let undoArgs: [String]
        if closing {
            if let target = s.terminal, target.host == host, target.target == name,
               (s.unitForDisplay(target)?.conversationBinding ?? ConversationBinding()) == unit.conversationBinding,
               s.chat.projectionIdentity(target, store: s) == selection, s.termGeneration == generation { s.closeTerminal() }
            guard let id = result.data?["history"]?["id"]?.string else {
                s.setToast(Toast(message: "Closed \(subject) to History", hint: remaining ?? "Open History to resume this session", error: false))
                return
            }
            undoArgs = ["history", "resume", id]
        } else {
            undoArgs = ["restart", unit.commandTarget]
        }
        s.setToast(Toast(message: closing ? "Closed \(subject) to History" : "Stopped \(subject)",
                         hint: remaining ?? (closing ? "History → Resume brings it back" : "Unit kept · Restart resumes it") + (stopped > 0 ? ", not its lanes" : ""),
                         error: false, undo: {
            let selection = s.terminal.map { s.chat.projectionIdentity($0, store: s) }
            let generation = s.termGeneration
            let pending = s.pendingSession
            Task {
                let restored = await s.action(undoArgs, host: host)
                if restored.succeeded, closing, s.active, s.termGeneration == generation,
                   s.pendingSession === pending, s.terminal.map({ s.chat.projectionIdentity($0, store: s) }) == selection,
                   let unit = restored.data?["unit"]?.decode(Unit.self), unit.unit_id != nil {
                    s.openTerminal(host, unit.displayName, unit: unit)
                }
            }
        }, undoLabel: closing ? "Bring back" : "Restart", undoTakesFocus: true), duration: 30)
    }
}
