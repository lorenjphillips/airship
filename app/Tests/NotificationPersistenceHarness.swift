import Foundation

// UI-only dependencies are inert; this harness never requests notifications or runs a command.
enum Tone { case ok, bad, warn, neutral }
enum AppIdentity { static let bundleID = "party.airship.test" }
enum Shell {
    static func run(_ path: String, _ args: [String], timeout: Double) async {
        fatalError("Unexpected subprocess")
    }
}

@main struct NotificationPersistenceHarness {
    @MainActor static func main() throws {
        let url = URL(fileURLWithPath: CommandLine.arguments[1])
        let notifier = Notifier(url: url, enabled: false)
        for _ in 0..<100 { notifier.unreachable("box-a", duration: 0) }
        notifier.flush()
        precondition(!FileManager.default.fileExists(atPath: url.path), "Healthy checks must not rewrite an unchanged ledger")
        notifier.unreachable("box-a", duration: 31)
        notifier.flush()
        let down = try JSONDecoder().decode(NotificationLedger.self, from: Data(contentsOf: url))
        precondition(down.keys.contains("unreachable:box-a"))
        notifier.unreachable("box-a", duration: 0)
        notifier.flush()
        let up = try JSONDecoder().decode(NotificationLedger.self, from: Data(contentsOf: url))
        precondition(!up.keys.contains("unreachable:box-a"))
        print("Notification persistence regressions passed")
    }
}
