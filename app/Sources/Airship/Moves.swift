import SwiftUI
import AppKit

struct MoveSource: Equatable {
    var host: String
    var name: String
    var unitID: String? = nil
    var target: String { host + ":" + (unitID ?? name) }
    var payload: String { unitID.map { "airship-move-v2\t\(host)\t\(name)\t" + $0 } ?? "airship-move\t\(host)\t\(name)" }
    static func recovery(_ move: MoveRecord) -> MoveSource? {
        guard move.state == "rolled_back", let host = move.from, !host.isEmpty,
              let id = move.unit_id, !id.isEmpty, let label = move.unit, !label.isEmpty else { return nil }
        let name = label.hasPrefix(host + ":") ? String(label.dropFirst(host.count + 1)) : label
        guard !name.isEmpty else { return nil }
        return MoveSource(host: host, name: name, unitID: id)
    }
    static func decode(_ text: String) -> MoveSource? {
        let pieces = text.split(separator: "\t", omittingEmptySubsequences: false)
        guard pieces.count == 3 && pieces[0] == "airship-move" || pieces.count == 4 && pieces[0] == "airship-move-v2" else { return nil }
        guard pieces.dropFirst().allSatisfy({ !$0.isEmpty && !$0.contains(where: \.isNewline) }) else { return nil }
        return MoveSource(host: String(pieces[1]), name: String(pieces[2]), unitID: pieces.count == 4 ? String(pieces[3]) : nil)
    }
}
struct PendingMove: Equatable {
    var source: MoveSource
    var to: String
    static func recovery(_ move: MoveRecord, to destination: String? = nil) -> PendingMove? {
        guard let source = MoveSource.recovery(move), let to = destination ?? move.to, !to.isEmpty, to != source.host else { return nil }
        return PendingMove(source: source, to: to)
    }
}
struct MoveRequest: Hashable {
    var target: String
    var destination: String
    var workspace: String?
    var when: String
    var leave: Set<String>

    func arguments(check: Bool) -> [String] {
        var args = check ? ["move", "check", target] : ["move", target]
        args += ["--to", destination, "--when", when]
        if let workspace { args += ["--workspace", workspace] }
        if !leave.isEmpty { args += ["--leave", leave.sorted().joined(separator: ",")] }
        return args
    }
}

struct MoveSheetState {
    var pending: PendingMove
    var when = "idle"
    var leave: Set<String> = []
    var workspace = ""
    var customWorkspace = false
    var report: MoveReport?
    private(set) var checkedRequest: MoveRequest?
    private(set) var checkID = UUID()
    var request: MoveRequest {
        MoveRequest(target: pending.source.target, destination: pending.to, workspace: customWorkspace ? workspace : nil, when: when, leave: leave)
    }
    var checked: Bool { checkedRequest == request }
    var afterBlockers: Bool { (report?.checks ?? []).contains { $0.grade == "wait" } }
    var canMove: Bool {
        guard let report, let verdict = report.verdict, ["ok", "warn", "wait", "fail"].contains(verdict) else { return false }
        if report.verdict == "fail" && !(report.checks ?? []).contains(where: { $0.grade == "fail" }) { return false }
        return !(report.checks ?? []).contains { $0.grade == "fail" && !($0.leavable == true && leave.contains($0.id ?? "")) }
    }
    mutating func invalidate() {
        checkID = UUID()
        checkedRequest = nil
        report = nil
    }
    mutating func beginCheck() -> UUID {
        invalidate()
        return checkID
    }
    func accepts(_ id: UUID, request: MoveRequest) -> Bool { checkID == id && self.request == request }
    mutating func completeCheck(_ id: UUID, request: MoveRequest, report: MoveReport?) {
        guard accepts(id, request: request) else { return }
        self.report = report
        checkedRequest = report == nil ? nil : request
    }
    func argv() -> [String] {
        var args = request.arguments(check: false)
        if afterBlockers { args += ["--after-blockers"] }
        return args + ["--detach"]
    }
}

enum MovePhase {
    /// The nine phases of a move in order (app.md §9).
    static let order = ["preflight", "reserve", "quiesce", "freeze", "snapshot", "transfer", "prepare", "fence", "start", "verify", "go", "release", "finalize"]
    static func label(_ phase: String?) -> String {
        ["preflight": "checking", "reserve": "reserving", "fence": "securing ownership", "finalize": "finishing", "quiesce": "waiting for idle", "freeze": "stopping", "snapshot": "packing", "transfer": "copying", "prepare": "rebuilding", "start": "starting", "verify": "verifying", "go": "handing over", "release": "cleaning up"][phase ?? ""] ?? phase ?? "moving"
    }
    /// Copy for a terminal-state record, verbatim from app.md §9.4; lives behind the row's `Info`.
    static func explanation(_ m: MoveRecord) -> String {
        if m.state == "frozen" { return "Not running anywhere. Work is safe on \(m.from ?? "source"). \(m.to ?? "Destination") can't be reached to confirm it stopped." }
        if m.state == "release_pending" { return "Running on \(m.to ?? "destination"). Cleanup on \(m.from ?? "source") didn't finish." }
        return "Move failed at \(m.failed_phase ?? m.phase ?? "unknown"): \(m.error ?? "see details"). Still on \(m.from ?? "source"), work intact." + (MoveSource.recovery(m) == nil ? " Select the original session to move again." : "")
    }
    static func stateChip(_ state: String?) -> (text: String, tone: Tone) {
        switch state {
        case "frozen": return ("frozen", .bad)
        case "rolled_back": return ("rolled back", .warn)
        case "release_pending": return ("cleanup pending", .warn)
        default: return (state ?? "moving", .neutral)
        }
    }
}
