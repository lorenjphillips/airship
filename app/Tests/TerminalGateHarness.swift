import Foundation

@main struct TerminalGateHarness {
    static func main() {
        var checks = 0
        func check(_ condition: Bool, _ message: String) {
            checks += 1
            precondition(condition, message)
        }
        let start: Double = 1_794_800_000
        let gate = TerminalGate(shown: start + 1.6)
        check(gate.state(started: start, activity: "starting", now: start + 1.6) == .starting, "a starting runtime is never attached")
        check(gate.state(started: start, activity: "idle", now: start + 1.6) == .starting, "a settled runtime still waits for the minimum age")
        check(gate.state(started: start, activity: "idle", now: start + 3.9) == .starting, "just under the minimum age")
        check(gate.state(started: start, activity: "idle", now: start + 4) == .attach, "settled at the minimum age")
        for activity in ["needs_you", "working", "asked", "blocked", "stopped"] {
            check(gate.state(started: start, activity: activity, now: start + 4.2) == .attach, activity + " counts as settled")
        }
        check(gate.state(started: start, activity: "starting", now: start + 9.9) == .starting, "still starting waits for the limit")
        check(gate.state(started: start, activity: "starting", now: start + 10) == .attach, "the limit attaches a unit that still reports starting")
        check(gate.state(started: start, activity: nil, now: start + 6) == .starting, "a missing activity is not settled")
        check(gate.state(started: start, activity: nil, now: start + 10) == .attach, "a missing activity never blocks past the limit")
        check(gate.state(started: start, activity: "unknown", now: start + 6) == .starting, "an unknown activity is not settled")

        check(gate.state(started: start, activity: "needs_you", dialog: true, now: start + 6) == .starting, "an open dialog is answered before the attach resizes it")
        check(gate.state(started: start, activity: "needs_you", dialog: true, now: start + 30) == .starting, "an open dialog holds past the start limit")
        check(gate.state(started: start, activity: "needs_you", dialog: true, now: start + 61.6) == .attach, "an open dialog never blocks the terminal for good")
        check(gate.state(started: start, activity: "unknown", dialog: false, now: start + 30) == .attach, "an answered dialog releases the terminal")

        let later = TerminalGate(shown: start + 3600)
        check(later.state(started: start, activity: "idle", now: start + 3600) == .attach, "an old unit attaches immediately")
        check(later.state(started: start, activity: "starting", now: start + 3600) == .attach, "an old unit attaches whatever it reports")
        check(later.state(started: start, activity: nil, now: start + 3600) == .attach, "an old unit without activity attaches")

        check(later.state(started: start, activity: "needs_you", dialog: true, now: start + 3600) == .attach, "an old unit with a dialog attaches immediately")

        let unknown = TerminalGate(shown: start)
        check(unknown.state(started: nil, activity: "idle", now: start) == .attach, "no start time and settled attaches")
        check(unknown.state(started: nil, activity: "starting", now: start + 5) == .starting, "no start time and starting waits")
        check(unknown.state(started: nil, activity: "starting", now: start + 10) == .attach, "no start time is bounded by the time on screen")

        let ahead = TerminalGate(shown: start)
        check(ahead.state(started: start + 120, activity: "idle", now: start + 5) == .starting, "a host clock ahead of this Mac waits")
        check(ahead.state(started: start + 120, activity: "idle", now: start + 10) == .attach, "a host clock ahead of this Mac is bounded by the time on screen")

        let seen = TerminalGate(shown: start)
        let same = seen.observing(process: "unit|a", generation: 3, seenProcess: "unit|a", seenGeneration: 3, now: start + 500)
        check(same == seen, "an unchanged attachment keeps the gate")
        let restarted = seen.observing(process: "unit|b", generation: 3, seenProcess: "unit|a", seenGeneration: 3, now: start + 500)
        check(restarted.relaunched == start + 500 && restarted.reattached == nil, "a new launch is observed")
        check(restarted.state(started: start, activity: "idle", now: start + 500.5) == .starting, "a restart waits even when the start time is old")
        check(restarted.state(started: start, activity: "idle", now: start + 504) == .attach, "a restart attaches once settled and old enough")
        check(restarted.state(started: start, activity: "starting", now: start + 509) == .starting, "a restart that is still starting waits")
        check(restarted.state(started: start, activity: "starting", now: start + 510) == .attach, "a restart is bounded by the limit")
        check(restarted.state(started: start + 502, activity: "idle", now: start + 505) == .starting, "a restart uses the newer start time")
        check(restarted.state(started: start + 502, activity: "idle", now: start + 506) == .attach, "a restart attaches after the newer start time ages")

        check(restarted.state(started: start, activity: "needs_you", dialog: true, now: start + 520) == .starting, "a restart holds for its dialog")

        let dropped = seen.observing(process: "unit|a", generation: 4, seenProcess: "unit|a", seenGeneration: 3, now: start + 500)
        check(dropped.reattached == start + 500 && dropped.relaunched == nil, "an ended attach is observed")
        check(dropped.state(started: start, activity: "idle", now: start + 501) == .reconnecting, "a reconnect waits for the feed to report a new launch")
        check(dropped.state(started: start, activity: "idle", now: start + 502) == .attach, "a reconnect to the same launch attaches after the recheck")
        let replaced = dropped.observing(process: "unit|b", generation: 4, seenProcess: "unit|a", seenGeneration: 4, now: start + 501)
        check(replaced.state(started: start + 500, activity: "starting", now: start + 501.5) == .starting, "a reconnect that finds a new launch waits for it to settle")
        check(replaced.state(started: start + 500, activity: "idle", now: start + 505) == .attach, "a reconnect to a new launch attaches once settled")
        print("\(checks) terminal gate checks passed")
    }
}
