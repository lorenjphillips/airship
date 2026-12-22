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
    var warning: String { "This also \(closing ? "closes" : "stops") " + (running.map { "\($0) running \($0 == 1 ? "lane" : "lanes")" } ?? "its running lanes") }
    func message(label: (String) -> String) -> String {
        guard !unreachable.isEmpty else { return warning + "." }
        return warning + ". " + unreachable.map(label).joined(separator: ", ") + " did not answer, so lanes there are not counted."
    }
    @MainActor func confirm(_ store: AirshipStore) async {
        await UnitActions.run(host, unit, store, closing: closing, withLanes: true)
    }
}

struct LaneOutcome: Equatable {
    let stopped: Int
    let notes: [String]

    init(_ data: JSONValue?) {
        func rows(_ key: String) -> [JSONValue] { data?[key]?.array ?? [] }
        func name(_ row: JSONValue) -> String { row["unit"]?.string?.split(separator: ":").last.map(String.init) ?? "A lane" }
        stopped = rows("stopped_lanes").count
        let left = rows("left_lanes").count, interrupted = rows("interrupted_lanes"), asking = rows("asking_lanes")
        var notes: [String] = []
        if left > 0 { notes.append("\(LaneStop.count(left)) still running") }
        if interrupted.count == 1 { notes.append("\(name(interrupted[0])) was interrupted and stays open") }
        if interrupted.count > 1 { notes.append("\(interrupted.count) interrupted lanes stay open: " + interrupted.map(name).joined(separator: ", ")) }
        for row in asking.prefix(2) { notes.append("\(name(row)) closed with a question" + (row["reason"]?.string.map { ": " + $0 } ?? "")) }
        if asking.count > 2 { notes.append("\(LaneStop.count(asking.count - 2)) more closed with a question, see History") }
        self.notes = notes
    }
    var hint: String? { notes.isEmpty ? nil : notes.joined(separator: "\n") }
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
        let outcome = LaneOutcome(result.data), stopped = outcome.stopped, remaining = outcome.hint
        let subject = name + (stopped > 0 ? " and \(LaneStop.count(stopped))" : "")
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
