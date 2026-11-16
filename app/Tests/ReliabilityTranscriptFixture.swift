import Foundation

@main struct ReliabilityTranscriptFixture {
    static func main() throws {
        let environment = ProcessInfo.processInfo.environment
        guard environment["AIRSHIP_TEST_CONTAINED"] == "1", environment["AIRSHIP_TEST_NO_SERVICES"] == "1",
              CommandLine.arguments.dropFirst().first == "transcript",
              let reply = environment["AIRSHIP_RELIABILITY_REPLY"],
              let trace = environment["AIRSHIP_RELIABILITY_TRACE_DIR"] else { exit(2) }
        try JSONSerialization.data(withJSONObject: Array(CommandLine.arguments.dropFirst()))
            .write(to: URL(fileURLWithPath: trace).appendingPathComponent(UUID().uuidString + ".json"))
        let event: [String: Any] = ["id": "synthetic-first-reply", "ts": 1, "kind": "assistant", "text": "Synthetic reply preserved."]
        let follow = CommandLine.arguments.contains("--follow")
        func emit(_ frame: [String: Any]) throws {
            var data = try JSONSerialization.data(withJSONObject: frame, options: [.sortedKeys])
            data.append(10)
            FileHandle.standardOutput.write(data)
        }
        let replied = FileManager.default.fileExists(atPath: reply)
        try emit(["schema": "airship/v1", "ok": true, "command": "transcript", "data": ["session_id": "synthetic-session", "events": replied ? [event] : [], "cursor": "synthetic-cursor"], "warnings": []])
        if follow, !replied {
            let deadline = Date().addingTimeInterval(10)
            while !FileManager.default.fileExists(atPath: reply), Date() < deadline { Thread.sleep(forTimeInterval: 0.05) }
            guard FileManager.default.fileExists(atPath: reply) else { exit(3) }
            try emit(["schema": "airship/v1", "event": ["type": "transcript", "data": event]])
        }
        if follow {
            DispatchQueue.global().asyncAfter(deadline: .now() + 15) { exit(4) }
            _ = FileHandle.standardInput.readDataToEndOfFile()
        }
    }
}
