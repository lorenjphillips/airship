import Foundation

enum Tone { case ok, bad, warn, neutral }
enum AppIdentity { static let bundleID = "party.airship.test" }
enum Shell {
    static func run(_ path: String, _ args: [String], timeout: Double) async {
        fatalError("Unexpected subprocess")
    }
}

@MainActor final class Bench {
    let start = Date(timeIntervalSince1970: 1_000_000)
    let notifier: Notifier
    var posts: [NotificationPost] = []
    var withdrawn: [String] = []
    init(url: URL? = nil, preferences: UserDefaults? = nil) {
        notifier = Notifier(url: url, enabled: false, preferences: preferences, now: start)
        notifier.onPost = { [unowned self] in posts.append($0) }
        notifier.onWithdraw = { [unowned self] in withdrawn.append($0) }
    }
    func at(_ seconds: TimeInterval) -> Date { start.addingTimeInterval(seconds) }
    func frame(_ seconds: TimeInterval, host: String = "box-a", units: [Unit] = [], decisions: [Decision] = [], events: [HostEvent] = [], free: Double = 60) {
        notifier.consume(host: host, label: host == "box-a" ? "Studio" : "Attic", frame: HostStatus(metrics: HostMetrics(mem_free_pct: free), units: units, decisions: decisions, events: events), now: at(seconds))
    }
    func advance(_ seconds: TimeInterval) { notifier.advance(now: at(seconds)) }
    func take() -> [NotificationPost] { defer { posts = [] }; return posts }
    func silence(_ host: String, _ seconds: ClosedRange<Int>, seen: TimeInterval) {
        for second in stride(from: seconds.lowerBound, through: seconds.upperBound, by: 5) {
            notifier.unreachable(host, label: host, stale: true, seen: at(seen), now: at(Double(second)))
            advance(Double(second))
        }
    }
}

@main struct NotificationPersistenceHarness {
    static let planner = Unit(title: "The PIN is 731", title_source: "local", name: "planner", role: "orchestrator", activity: "working", unit_id: "u-planner")
    static func lane(_ name: String, _ activity: String = "working", blocked: Blocked? = nil) -> Unit {
        Unit(name: name, role: "lane", activity: activity, blocked: blocked, owner: "studio:u-planner", unit_id: "u-" + name)
    }
    static func exited(_ seq: Int, _ unit: String, _ attention: String?) -> HostEvent {
        HostEvent(seq: seq, type: "exited", attention: attention, level: "normal", unit: unit, title: unit + " exited", key: "exited:\(unit):x")
    }
    static func question(_ seq: Int, _ id: String, attention: String? = "needs_you", ts: Double? = nil) -> HostEvent {
        HostEvent(seq: seq, ts: ts, type: "decision", attention: attention, unit: "planner", title: "Decision requested", body: "Ship it?", key: "decision:" + id)
    }
    static func prompt(_ seq: Int, _ unit: String, _ attention: String?, _ fingerprint: String = "f1") -> HostEvent {
        HostEvent(seq: seq, type: "blocked", attention: attention, unit: unit, body: "Continue?", key: "blocked:\(unit):\(fingerprint)", data: .object(["fingerprint": .string(fingerprint)]))
    }

    @MainActor static func main() throws {
        let directory = URL(fileURLWithPath: CommandLine.arguments[1]).deletingLastPathComponent()
        lanes()
        questions()
        settings()
        bursts()
        startup(directory.appendingPathComponent("ledger.json"))
        try upgrade(directory.appendingPathComponent("older-ledger.json"))
        outages()
        memory()
        orchestrators()
        print("Notification regressions passed")
    }

    @MainActor static func lanes() {
        for attention in ["activity", nil] {
            let bench = Bench()
            bench.frame(0, units: [planner, lane("tests")])
            bench.frame(5, units: [planner, lane("tests", "done")], events: [exited(1, "tests", attention)])
            bench.frame(10, units: [planner], events: [exited(1, "tests", attention), exited(2, "lane-5a92b1e5", attention)])
            bench.advance(60)
            precondition(bench.posts.isEmpty, "An owned lane's exit posts nothing, listed or not")
        }
        let bench = Bench()
        bench.frame(0, units: [planner])
        bench.frame(5, units: [planner, lane("lane-5a92b1e5", "done")], events: [exited(1, "lane-5a92b1e5", "finished")])
        bench.advance(40)
        let post = bench.take()
        precondition(post.count == 1 && !post[0].sound && post[0].title == "A lane of planner · Studio", "Generated names are never shown")
        precondition(post[0].thread == "thread:u-planner" && post[0].target == .thread(host: "box-a", unit: "lane-5a92b1e5"))
        precondition(NotificationNames.generated("lane-02218771") && !NotificationNames.generated("fix-decade") && !NotificationNames.generated("planner"))
    }

    @MainActor static func questions() {
        for attention in ["needs_you", nil] {
            let bench = Bench(), open = Decision(id: "d1", status: "open")
            bench.frame(0, units: [planner])
            bench.frame(5, units: [planner], decisions: [open], events: [question(1, "d1", attention: attention)])
            bench.frame(6, units: [planner], decisions: [open], events: [question(1, "d1", attention: attention)])
            let post = bench.take()
            precondition(post.count == 1 && post[0].sound && post[0].title == "planner · Studio" && post[0].target == .decision("d1"), "A question posts at once with sound and without the private title")
            precondition(bench.withdrawn.isEmpty)
            bench.frame(9, units: [planner], events: [question(1, "d1", attention: attention)])
            precondition(bench.withdrawn == [post[0].id], "An answered question is withdrawn")
        }
        let bench = Bench(), blocked = Blocked(fingerprint: "f1")
        bench.frame(0, units: [planner, lane("tests")])
        bench.frame(5, units: [planner, lane("tests")], events: [prompt(1, "tests", "needs_you")])
        precondition(bench.posts.isEmpty)
        bench.frame(8, units: [planner, lane("tests", blocked: blocked)], events: [prompt(1, "tests", "needs_you")])
        precondition(bench.take().count == 1, "A prompt event that arrives before its unit state is not lost")
        bench.frame(12, units: [planner, lane("tests", blocked: Blocked(fingerprint: "f2"))])
        precondition(bench.withdrawn == ["box-a:1"], "A prompt that is gone is withdrawn")
        let quiet = lane("tests", blocked: blocked)
        precondition(Notifier.isQuietPrompt(quiet, events: [prompt(1, "tests", "activity")]))
        precondition(!Notifier.isQuietPrompt(quiet, events: [prompt(1, "tests", "activity"), prompt(2, "tests", "needs_you")]), "An escalated prompt counts on the badge")
        precondition(!Notifier.isQuietPrompt(quiet, events: [prompt(1, "tests", nil)]))
        bench.notifier.isViewing = { host, unit in host == "box-a" && unit == "planner" }
        bench.frame(15, units: [planner], decisions: [Decision(id: "d2", status: "open")], events: [question(3, "d2")])
        precondition(bench.posts.isEmpty, "The thread in the focused window posts nothing")
        bench.notifier.isViewing = { _, _ in false }
        var ended = planner; ended.activity = "failed"
        bench.frame(20, units: [ended], events: [exited(4, "planner", "needs_you")])
        precondition(bench.take().count == 1 && bench.notifier.endedCount == 1)
        bench.frame(25, units: [planner])
        precondition(bench.notifier.endedCount == 0 && bench.withdrawn.last == "box-a:4", "Restarting an ended orchestrator handles its notice")
    }

    @MainActor static func settings() {
        let suite = "airship.notifications." + UUID().uuidString
        guard let defaults = UserDefaults(suiteName: suite) else { preconditionFailure() }
        defer { defaults.removePersistentDomain(forName: suite) }
        let kinds: [NotificationClass] = NotificationClass.allCases
        for kind in kinds {
            for style in NotificationStyle.allCases {
                let bench = Bench()
                bench.notifier.preferences.set(style, for: kind)
                bench.frame(0, units: [planner])
                let event = kind == .needsYou ? question(1, "d1") : exited(1, "planner", kind.rawValue)
                bench.frame(5, units: [planner], decisions: [Decision(id: "d1", status: "open")], events: [event])
                bench.advance(40)
                let posts = bench.take()
                precondition(posts.map(\.sound) == (style == .off ? [] : [style == .sound]), "\(kind) follows \(style)")
            }
        }
        let bench = Bench(preferences: defaults)
        bench.notifier.preferences.set(.sound, for: .machine)
        bench.notifier.preferences.pause(until: bench.at(3600))
        let restored = NotificationPreferences(defaults)
        precondition(restored.style(.machine) == .sound && restored.isPaused(bench.at(3599)) && !restored.isPaused(bench.at(3600)), "Choices survive a restart")
        bench.frame(0, units: [planner])
        bench.frame(5, units: [planner], decisions: [Decision(id: "d1", status: "open")], events: [exited(1, "planner", "finished"), exited(2, "planner", "machine"), question(3, "d1")])
        bench.advance(40)
        let paused = bench.take()
        precondition(paused.map(\.kind) == [.needsYou] && !paused[0].sound, "A pause lets only Needs you through, silently")
        for second in stride(from: 90.0, through: 3640, by: 50) { bench.advance(second) }
        precondition(bench.posts.isEmpty && bench.notifier.preferences.pausedUntil == nil, "Nothing held back by a pause is replayed")
    }

    @MainActor static func bursts() {
        let bench = Bench()
        bench.frame(0, units: [planner]); bench.frame(0, host: "box-b")
        bench.frame(1, units: [planner], events: [exited(1, "build", "finished")])
        bench.frame(9, host: "box-b", events: [exited(1, "docs", "finished"), exited(2, "lint", "finished")])
        bench.advance(20)
        precondition(bench.posts.isEmpty)
        bench.advance(31)
        let burst = bench.take()
        precondition(burst.count == 1 && burst[0].title == "3 threads finished" && burst[0].body.contains("build · Studio"), "A burst becomes one notice with a count")
        bench.frame(40, events: [exited(5, "solo", "finished")])
        bench.advance(71)
        precondition(bench.take().map(\.title) == ["solo · Studio"])
    }

    @MainActor static func startup(_ url: URL) {
        let open = Decision(id: "d2", status: "open")
        let events = [exited(1, "build", "finished"), question(2, "d1"), question(3, "d2"), prompt(4, "gone", nil)]
        let first = Bench(url: url)
        first.frame(0, units: [planner], decisions: [open], events: events)
        first.advance(40)
        precondition(first.take().map(\.target) == [.decision("d2")], "Launch posts only what still needs a person")
        first.notifier.settle(now: first.at(5000))
        let late = [question(5, "d3"), exited(6, "docs", "finished"), exited(7, "lint", "machine")]
        first.frame(5001, units: [planner], decisions: [open, Decision(id: "d4", status: "open")], events: events + late + [question(8, "d4")])
        var stale = exited(9, "late", "finished"); stale.ts = first.at(4000).timeIntervalSince1970
        first.frame(5003, units: [planner], decisions: [open, Decision(id: "d4", status: "open")], events: [stale])
        first.advance(5040)
        precondition(first.take().map(\.target) == [.decision("d4")], "Waking replays nothing that has passed")
        first.notifier.flush()
        let second = Bench(url: url)
        second.frame(0, units: [planner], decisions: [Decision(id: "d4", status: "open")], events: events + late)
        second.advance(40)
        precondition(second.posts.isEmpty && second.withdrawn == ["box-a:3"], "A restart repeats nothing and withdraws what was answered meanwhile")
    }

    @MainActor static func upgrade(_ url: URL) throws {
        try Data(#"{"sequences":{"box-a":7},"keys":["lane:box-a:x:1.0","memory:box-a"]}"#.utf8).write(to: url)
        let bench = Bench(url: url)
        bench.frame(0, units: [planner], decisions: [Decision(id: "d1", status: "open")], events: [question(7, "d1")])
        precondition(bench.posts.isEmpty && bench.withdrawn == ["memory:box-a"], "An older ledger keeps its place")
    }

    @MainActor static func outages() {
        let bench = Bench()
        bench.silence("cached", 0...600, seen: -43_200)
        precondition(bench.posts.isEmpty, "Hosts that never reported stay silent")
        bench.frame(600)
        bench.silence("box-a", 605...895, seen: 600)
        precondition(bench.posts.isEmpty, "A live host is not reported before 5 minutes")
        bench.silence("box-a", 900...1000, seen: 600)
        let down = bench.take()
        precondition(down.count == 1 && down[0].kind == .machine && down[0].title == "box-a" && !down[0].sound, "Five silent minutes are reported once")
        bench.notifier.unreachable("box-a", stale: false, seen: bench.at(1005), now: bench.at(1005))
        precondition(bench.withdrawn == ["unreachable:box-a"], "Recovery withdraws the notice")
        bench.notifier.settle(now: bench.at(30_000))
        bench.silence("box-a", 30_005...30_295, seen: 1005)
        precondition(bench.posts.isEmpty, "Silence across sleep is not counted")
        bench.silence("box-a", 30_300...30_340, seen: 1005)
        precondition(bench.take().count == 1, "A host still silent after wake is reported")
        bench.notifier.unreachable("box-a", stale: false, seen: bench.at(30_345), now: bench.at(30_345))
        bench.silence("box-a", 37_545...37_840, seen: 30_345)
        precondition(bench.posts.isEmpty, "A long pause between checks restarts the clock even without a wake event")
        bench.silence("box-a", 37_845...37_880, seen: 30_345)
        precondition(bench.take().count == 1)

        let pair = Bench()
        pair.frame(0); pair.frame(0, host: "box-b")
        for second in stride(from: 5, through: 340, by: 5) {
            for host in ["box-a", "box-b"] { pair.notifier.unreachable(host, label: host, stale: true, seen: pair.at(0), now: pair.at(Double(second))) }
            pair.advance(Double(second))
        }
        precondition(pair.posts.map(\.title) == ["2 machines need a look"])
        let group = pair.posts[0].id
        pair.notifier.unreachable("box-a", stale: false, seen: pair.at(345), now: pair.at(345))
        precondition(!pair.withdrawn.contains(group))
        pair.notifier.unreachable("box-b", stale: false, seen: pair.at(345), now: pair.at(345))
        precondition(pair.withdrawn.contains(group), "A grouped notice goes once every machine is back")
        pair.frame(350, events: [exited(1, "build", "finished")])
        pair.advance(385)
        precondition(pair.posts.count == 1, "Reconnecting replays nothing")
    }

    @MainActor static func memory() {
        let bench = Bench()
        for second in stride(from: 0.0, through: 280, by: 20) { bench.frame(second, free: 9); bench.advance(second) }
        bench.frame(290, free: 40); bench.frame(295, free: 9)
        for second in stride(from: 300.0, through: 590, by: 10) { bench.advance(second) }
        precondition(bench.posts.isEmpty, "Memory must stay low for 5 minutes")
        for second in stride(from: 595.0, through: 640, by: 5) { bench.advance(second) }
        precondition(bench.take().map(\.body) == ["Memory is low: 9% free"])
        bench.frame(645, free: 40)
        precondition(bench.withdrawn == ["memory:box-a"])
    }

    @MainActor static func orchestrators() {
        let bench = Bench()
        func report(_ activity: String, running: Int, _ seconds: TimeInterval) {
            var unit = planner; unit.activity = activity
            bench.notifier.orchestrators([(host: "box-a", label: "Studio", unit: unit, running: running)], now: bench.at(seconds))
            bench.advance(seconds)
        }
        report("working", running: 0, 0); report("idle", running: 0, 40)
        report("idle", running: 2, 80); report("idle", running: 1, 120); report("idle", running: 0, 130)
        report("working", running: 0, 150); report("idle", running: 0, 170); report("idle", running: 0, 205)
        precondition(bench.posts.isEmpty, "The notice waits for every lane and for the turn that reads their reports")
        report("idle", running: 0, 215); report("idle", running: 0, 250); report("idle", running: 0, 300)
        let done = bench.take()
        precondition(done.count == 1 && done[0].title == "planner · Studio" && !done[0].sound)
        report("idle", running: 1, 340); report("stopped", running: 0, 345)
        for second in stride(from: 350.0, through: 500, by: 50) { report("idle", running: 0, second) }
        precondition(bench.posts.isEmpty, "Stopping an orchestrator is not a finish")
        report("idle", running: 1, 520)
        bench.notifier.settle(now: bench.at(9000))
        report("idle", running: 0, 9001); report("idle", running: 0, 9050); report("idle", running: 0, 9100)
        precondition(bench.posts.isEmpty, "A finish that happened during sleep is not replayed")
    }
}
