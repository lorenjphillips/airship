import Foundation

@main struct TerminalGateHarness {
    static func main() {
        var checks = 0
        func check(_ condition: Bool, _ message: String) {
            checks += 1
            precondition(condition, message)
        }
        checkWindow(check)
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
        let same = seen.observing(process: "unit|a", seenProcess: "unit|a", now: start + 500)
        check(same == seen, "an unchanged attachment keeps the gate")
        let restarted = seen.observing(process: "unit|b", seenProcess: "unit|a", now: start + 500)
        check(restarted.state(started: start, activity: "idle", now: start + 500.5) == .starting, "a restart waits even when the start time is old")
        check(restarted.state(started: start, activity: "idle", now: start + 504) == .attach, "a restart attaches once settled and old enough")
        check(restarted.state(started: start, activity: "starting", now: start + 509) == .starting, "a restart that is still starting waits")
        check(restarted.state(started: start, activity: "starting", now: start + 510) == .attach, "a restart is bounded by the limit")
        check(restarted.state(started: start + 502, activity: "idle", now: start + 505) == .starting, "a restart uses the newer start time")
        check(restarted.state(started: start + 502, activity: "idle", now: start + 506) == .attach, "a restart attaches after the newer start time ages")

        check(restarted.state(started: start, activity: "needs_you", dialog: true, now: start + 520) == .starting, "a restart holds for its dialog")

        let clock = ContinuousClock.now
        let target = TermTarget(host: "studio", target: "worker", title: "Worker")
        let ready = Unit(name: target.target, activity: "idle", started: start, unit_id: "unit", launch_id: "a")
        let attachment = TerminalAttachment(target: target, unit: ready)
        let process = attachment.process
        var policy = TerminalReconnect()
        for expected: Duration in [.milliseconds(300), .seconds(2), .seconds(6)] {
            guard let delay = policy.next(lifetime: 0.1) else { preconditionFailure("retry stopped early") }
            let retry = TerminalRetry(attachment: attachment, current: ready, backoff: delay, now: clock)
            func state(at offset: Duration) -> TerminalGate.State {
                same.state(started: start, activity: "idle", reconnecting: retry.pending(for: process, at: clock + offset), now: start + 500)
            }
            check(state(at: expected - .milliseconds(1)) == .reconnecting, "a retry honors backoff")
            check(state(at: expected) == .attach, "a ready retry attaches at its deadline without another recheck")
        }
        let manual = TerminalRetry(attachment: attachment, current: ready, backoff: 0, now: clock)
        let waiting = manual.pending(for: process, at: clock)
        check(same.state(started: start, activity: "idle", reconnecting: waiting, now: start + 500) == .attach, "manual reconnect to a ready process is immediate")
        check(gate.state(started: start, activity: "idle", reconnecting: waiting, now: start + 2) == .starting, "manual reconnect still protects a young runtime")
        check(gate.state(started: start, activity: "needs_you", dialog: true, reconnecting: waiting, now: start + 30) == .starting, "manual reconnect still protects a startup dialog")

        var other = ready
        other.launch_id = "b"
        var starting = ready
        starting.activity = "starting"
        for current: Unit? in [other, starting, nil] {
            let guarded = TerminalRetry(attachment: attachment, current: current, backoff: 0, now: clock)
            check(guarded.pending(for: process, at: clock), "manual reconnect requires a confirmed same-process launch")
        }
        let uncertain = TerminalRetry(attachment: attachment, current: nil, backoff: 0.3, now: clock)
        check(uncertain.pending(for: process, at: clock + .seconds(1)), "an unconfirmed process gets a feed recheck")
        check(!uncertain.pending(for: process, at: clock + .seconds(2)), "the recheck runs concurrently with short backoff")
        let slow = TerminalRetry(attachment: attachment, current: nil, backoff: 6, now: clock)
        check(!slow.pending(for: process, at: clock + .seconds(6)), "long backoff covers the full recheck")
        let replacement = TerminalAttachment(target: target, unit: other)
        check(!slow.pending(for: replacement.process, at: clock), "a new launch never inherits the old process deadline")
        let replaced = same.observing(process: replacement.process, seenProcess: process, now: start + 501)
        check(replaced.state(started: start + 500, activity: "starting", now: start + 501.5) == .starting, "a reconnect that finds a new launch waits for it to settle")
        check(replaced.state(started: start + 500, activity: "idle", now: start + 505) == .attach, "a reconnect to a new launch attaches once settled")
        print("\(checks) terminal gate checks passed")
    }

    private static func checkWindow(_ check: (Bool, String) -> Void) {
        let main = NSObject(), firstShell = NSObject(), secondShell = NSObject(), settings = NSObject()
        let windows = [main, firstShell, secondShell]
        let terminals = windows.map { _ in NSObject() }
        let field = NSObject()
        func recipients(event: NSObject?, key: NSObject, responder: NSObject? = nil, composing: Bool = false) -> [Int] {
            windows.indices.filter { i in
                TerminalWindow.acceptsClipboard(eventWindow: event, window: windows[i], isKey: key === windows[i],
                                                responder: responder ?? terminals[i], terminal: terminals[i], composing: composing)
            }
        }
        for index in windows.indices {
            let key = windows[index]
            check(recipients(event: key, key: key) == [index], "only the focused terminal receives the paste")
            check(recipients(event: key, key: settings).isEmpty, "a former key window cannot consume the event")
            check(recipients(event: settings, key: key).isEmpty, "a terminal cannot intercept another window's paste")
            check(recipients(event: key, key: key, responder: field).isEmpty, "a field in a terminal window keeps its paste")
            check(recipients(event: key, key: key, composing: true).isEmpty, "marked text keeps its input path")
        }
        check(recipients(event: settings, key: settings).isEmpty, "settings keeps clipboard shortcuts")
        check(recipients(event: nil, key: main).isEmpty, "windowless events reach no terminal monitor")

        var window = TerminalWindow()
        var changes: [Bool] = []
        func update(_ visible: Bool?, minimized: Bool = false, hidden: Bool = false) {
            window.update(occlusionVisible: visible, minimized: minimized, hidden: hidden) { changes.append($0) }
        }
        update(nil)
        update(false)
        check(changes == [false], "a covered mount starts hidden")
        update(true)
        update(false)
        update(false, minimized: true)
        update(true, minimized: true)
        check(changes == [false, true, false], "cover stops rendering and a minimized window stays hidden")
        update(true)
        update(true, hidden: true)
        update(true)
        update(nil)
        update(true)
        check(changes == [false, true, false, true, false, true, false, true], "unhide and remount each request a fresh frame")
    }
}
