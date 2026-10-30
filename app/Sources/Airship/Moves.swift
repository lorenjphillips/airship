import SwiftUI
import AppKit

struct MoveSource: Equatable {
    var host: String
    var name: String
    var target: String { host + ":" + name }
    var payload: String { "airship-move\t\(host)\t\(name)" }
    static func decode(_ text: String) -> MoveSource? {
        let pieces = text.split(separator: "\t", omittingEmptySubsequences: false)
        guard pieces.count == 3, pieces[0] == "airship-move", !pieces[1].isEmpty, !pieces[2].isEmpty else { return nil }
        return MoveSource(host: String(pieces[1]), name: String(pieces[2]))
    }
}
struct PendingMove: Equatable { var source: MoveSource; var to: String }
struct MoveSheetState {
    var pending: PendingMove
    var when = "idle"
    var leave: Set<String> = []
    var report: MoveReport?
    var afterBlockers: Bool { (report?.checks ?? []).contains { $0.grade == "wait" } }
    var canMove: Bool {
        guard let report, let verdict = report.verdict, ["ok", "warn", "wait", "fail"].contains(verdict) else { return false }
        if report.verdict == "fail" && !(report.checks ?? []).contains(where: { $0.grade == "fail" }) { return false }
        return !(report.checks ?? []).contains { $0.grade == "fail" && !($0.leavable == true && leave.contains($0.id ?? "")) }
    }
    func argv() -> [String] {
        var a = ["move", pending.source.target, "--to", pending.to, "--when", when]
        if !leave.isEmpty { a += ["--leave", leave.sorted().joined(separator: ",")] }
        if afterBlockers { a += ["--after-blockers"] }
        return a + ["--detach"]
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
        return "Move failed at \(m.failed_phase ?? m.phase ?? "unknown"): \(m.error ?? "see details"). Still on \(m.from ?? "source"), work intact."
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
