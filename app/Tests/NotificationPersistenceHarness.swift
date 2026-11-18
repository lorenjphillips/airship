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
        print("Notification persistence regressions passed")
    }
}
