import Foundation

enum Tone { case ok, bad, warn, neutral }
enum AppIdentity { static let bundleID = "party.airship.test" }
enum Shell {
    static func run(_ path: String, _ args: [String], timeout: Double) async {
        fatalError("Unexpected subprocess")
    }
}

@main struct NotificationPersistenceHarness {
    @MainActor static func main() throws {
        for content in ["My recovery code is maple-cedar-elm", "The PIN is 731", "Use passphrase amber meadow lake"] {
            let unit = Unit(title: content, title_source: "local", name: "fixture")
            precondition(Notifier.conversationTitle(unit, host: "box") == "fixture · box")
        }
        let url = URL(fileURLWithPath: CommandLine.arguments[1])
        let notifier = Notifier(url: url, enabled: false)
        let start = Date()
        func reported() -> Bool {
            notifier.flush()
            guard let data = try? Data(contentsOf: url), let ledger = try? JSONDecoder().decode(NotificationLedger.self, from: data) else { return false }
            return ledger.keys.contains("unreachable:box-a")
        }
        for _ in 0..<100 { notifier.unreachable("box-a", stale: false, seen: start, now: start) }
        notifier.unreachable("box-a", stale: true, seen: start.addingTimeInterval(-43_200), now: start.addingTimeInterval(1))
        notifier.unreachable("box-a", stale: true, seen: start.addingTimeInterval(-43_200), now: start.addingTimeInterval(45))
        notifier.flush()
        precondition(!FileManager.default.fileExists(atPath: url.path), "Healthy checks and cached hosts that never reported must not notify or rewrite the ledger")
        notifier.consume(host: "box-a", frame: HostStatus(id: "box-a"), focus: { _ in })
        notifier.unreachable("box-a", stale: true, seen: start.addingTimeInterval(40), now: start.addingTimeInterval(60))
        precondition(!reported(), "A live host is not reported before the real threshold")
        notifier.unreachable("box-a", stale: true, seen: start.addingTimeInterval(40), now: start.addingTimeInterval(71))
        precondition(reported(), "A host that was live and then went silent for the threshold is reported")
        notifier.unreachable("box-a", stale: false, seen: start.addingTimeInterval(75), now: start.addingTimeInterval(75))
        precondition(!reported(), "Recovery clears the report")
        let woke = start.addingTimeInterval(30_000)
        notifier.settle(now: woke)
        notifier.unreachable("box-a", stale: true, seen: start.addingTimeInterval(75), now: woke.addingTimeInterval(5))
        precondition(!reported(), "Silence across sleep is not reported in the first seconds after wake")
        notifier.unreachable("box-a", stale: true, seen: start.addingTimeInterval(75), now: woke.addingTimeInterval(31))
        precondition(reported(), "A host still silent after wake is reported once the threshold passes")
        notifier.unreachable("box-a", stale: false, seen: woke.addingTimeInterval(35), now: woke.addingTimeInterval(35))
        let paused = woke.addingTimeInterval(7_200)
        notifier.unreachable("box-a", stale: true, seen: woke.addingTimeInterval(35), now: paused)
        precondition(!reported(), "A long pause between checks restarts the clock even without a wake event")
        notifier.unreachable("box-a", stale: true, seen: woke.addingTimeInterval(35), now: paused.addingTimeInterval(31))
        precondition(reported())
        notifier.unreachable("box-a", stale: false, seen: paused, now: paused.addingTimeInterval(32))
        precondition(!reported())
        var posts: [(String, Notifier.Alert)] = []
        notifier.onPost = { posts.append(($0, $1)) }
        func lane(_ name: String, _ activity: String) -> Unit { Unit(name: name, role: "lane", activity: activity, started: 1) }
        let ended = HostStatus(units: [lane("a", "done"), lane("b", "failed")], events: [
            HostEvent(attention: "activity", seq: 1, type: "exited", level: "quiet", unit: "a", title: "A lane of planner exited"),
            HostEvent(attention: "activity", seq: 2, type: "exited", level: "quiet", unit: "closed", title: "A lane of planner exited"),
            HostEvent(attention: "needs_you", seq: 3, type: "blocked", level: "urgent", unit: "lane-5a92b1e5", title: "A lane of planner needs you", body: "Continue?")])
        for _ in 0..<2 { notifier.consume(host: "box-c", frame: ended, focus: { _ in }) }
        precondition(posts.count == 1 && posts[0].0 == "A lane of planner needs you · box-c" && posts[0].1 == .urgent, "Activity stays silent and a waiting lane is named by its title")
        posts = []
        func report(_ activity: String, running: Int, after seconds: TimeInterval) {
            notifier.orchestrators([(host: "box-c", label: "Box C", unit: Unit(name: "planner", role: "orchestrator", activity: activity), running: running)], now: start.addingTimeInterval(seconds), focus: { _, _ in })
        }
        report("working", running: 0, after: 0); report("idle", running: 0, after: 100)
        precondition(posts.isEmpty, "A turn without lanes sends no finished notice")
        report("idle", running: 2, after: 200); report("idle", running: 1, after: 400); report("idle", running: 0, after: 410)
        report("working", running: 0, after: 430); report("idle", running: 0, after: 440)
        precondition(posts.isEmpty, "The notice waits for every lane and for the turn that reads their reports")
        report("idle", running: 0, after: 495); report("idle", running: 0, after: 900)
        precondition(posts.count == 1 && posts[0].0 == "planner · Box C" && posts[0].1 == .normal)
        report("idle", running: 1, after: 1000); report("stopped", running: 0, after: 1010); report("idle", running: 0, after: 2000)
        precondition(posts.count == 1, "Stopping an orchestrator is not a finish")
        print("Notification persistence regressions passed")
    }
}
