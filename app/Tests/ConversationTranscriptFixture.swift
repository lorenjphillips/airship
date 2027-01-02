import Foundation

@main struct ConversationTranscriptFixture {
    static func main() throws {
        let env = ProcessInfo.processInfo.environment
        guard env["AIRSHIP_TEST_CONTAINED"] == "1", env["AIRSHIP_TEST_NO_SERVICES"] == "1",
              CommandLine.arguments.count > 2, CommandLine.arguments[1] == "transcript",
              let root = env["AIRSHIP_CONVERSATION_ROOT"] else { exit(2) }
        let directory = URL(fileURLWithPath: root).appendingPathComponent(CommandLine.arguments[2])
        let trace = directory.appendingPathComponent("calls")
        try FileManager.default.createDirectory(at: trace, withIntermediateDirectories: true)
        try JSONSerialization.data(withJSONObject: ["pid": ProcessInfo.processInfo.processIdentifier, "args": Array(CommandLine.arguments.dropFirst())]).write(to: trace.appendingPathComponent(UUID().uuidString))
        let transcript = directory.appendingPathComponent("transcript.json")
        let expected = try? String(contentsOf: directory.appendingPathComponent("expected"), encoding: .utf8)
        func emit(_ object: [String: Any]) throws {
            var bytes = try JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
            bytes.append(10); FileHandle.standardOutput.write(bytes)
        }
        func page() throws -> [String: Any]? {
            guard FileManager.default.fileExists(atPath: transcript.path) else { return nil }
            return try JSONSerialization.jsonObject(with: Data(contentsOf: transcript)) as? [String: Any]
        }
        var missing = ["session_id": expected as Any? ?? NSNull(), "events": [], "reason": expected == nil ? "session_unknown" : "transcript_missing"] as [String: Any]
        if let bytes = try? Data(contentsOf: directory.appendingPathComponent("identity.json")), let identity = try JSONSerialization.jsonObject(with: bytes) as? [String: Any] {
            for key in ["unit_id", "launch_id", "conversation_revision", "session_id"] { missing[key] = identity[key] }
            missing["reason"] = identity["session_id"] is String ? "transcript_missing" : "session_unknown"
        }
        let first = try page()
        try emit(["schema": "airship/v1", "ok": true, "data": first ?? missing])
        if !CommandLine.arguments.contains("--follow") { return }
        let ended = DispatchSemaphore(value: 0)
        DispatchQueue.global().async {
            _ = FileHandle.standardInput.readDataToEndOfFile()
            if CommandLine.arguments.contains("--record-eof") {
                try? Data().write(to: directory.appendingPathComponent("stdin-eof"))
            }
            ended.signal()
        }
        var seen: [String: Data] = [:]
        for event in first?["events"] as? [[String: Any]] ?? [] {
            if let id = event["id"] as? String { seen[id] = try JSONSerialization.data(withJSONObject: event, options: [.sortedKeys]) }
        }
        var ownership = first.map { data in ["unit_id", "launch_id", "conversation_revision", "session_id"].map { String(describing: data[$0] ?? "") } }
        let expired = directory.appendingPathComponent("late-exit")
        let deadline = DispatchTime.now() + 25
        while DispatchTime.now() < deadline {
            if ended.wait(timeout: .now() + 0.02) == .success { return }
            if let damaged = try? Data(contentsOf: directory.appendingPathComponent("stream-loss")) {
                FileHandle.standardOutput.write(damaged)
                return try awaitShutdown()
            }
            guard let data = try page() else { continue }
            let currentOwnership = ["unit_id", "launch_id", "conversation_revision", "session_id"].map { String(describing: data[$0] ?? "") }
            if ownership != currentOwnership {
                let initial = ownership == nil && missing["reason"] as? String == "session_unknown" && data["session_id"] is String
                ownership = currentOwnership
                var identity: [String: Any] = [:]
                for key in ["unit_id", "launch_id", "conversation_revision", "session_id"] { identity[key] = data[key] }
                if initial { identity["events"] = []; identity["before"] = data["before"] }
                try emit(["schema": "airship/v1", "event": ["type": "transcript_reset", "data": identity]])
                if !initial { return try awaitShutdown() }
            }
            for event in data["events"] as? [[String: Any]] ?? [] {
                guard let id = event["id"] as? String else { continue }
                let encoded = try JSONSerialization.data(withJSONObject: event, options: [.sortedKeys])
                if seen[id] != encoded {
                    try emit(["schema": "airship/v1", "event": ["type": "transcript", "data": event]])
                    seen[id] = encoded
                }
            }
        }
        try Data().write(to: expired)

        func awaitShutdown() throws {
            if ended.wait(timeout: .now() + 4) == .timedOut {
                try Data().write(to: expired)
                _ = ended.wait(timeout: .now() + 1)
            }
        }
    }
}
