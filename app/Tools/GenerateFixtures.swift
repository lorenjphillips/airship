import Foundation

@main
struct GenerateFixtures {
    static func main() throws {
        let source = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
        let repository = source.deletingLastPathComponent().deletingLastPathComponent()
        let root = CommandLine.arguments.count > 1 ? URL(fileURLWithPath: CommandLine.arguments[1]) : repository
        let inputs = try JSONSerialization.jsonObject(with: Data(contentsOf: source.appendingPathComponent("FixtureInputs.json")))
        guard let groups = inputs as? [String: [String: Any]] else { throw CocoaError(.fileReadCorruptFile) }
        for (group, fixtures) in groups {
            let directory = root.appendingPathComponent(group == "app" ? "app/Fixtures" : "ios/Sources/AirshipMobileCore/Fixtures")
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            for (name, fixture) in fixtures {
                guard !name.contains("/"), name.hasSuffix(".json") || name.hasSuffix(".jsonl") else { throw CocoaError(.fileReadCorruptFile) }
                var output = Data()
                if name.hasSuffix(".jsonl"), let events = fixture as? [[String: Any]] {
                    for event in events {
                        output.append(try JSONSerialization.data(withJSONObject: event, options: [.sortedKeys, .withoutEscapingSlashes]))
                        output.append(10)
                    }
                } else {
                    output = try JSONSerialization.data(withJSONObject: fixture, options: [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes])
                    output.append(10)
                }
                try output.write(to: directory.appendingPathComponent(name), options: .atomic)
            }
        }
        func letters(_ index: Int) -> String {
            var value = "", index = index
            repeat {
                value = String(UnicodeScalar(UInt8(97 + index % 26))) + value
                index = index / 26 - 1
            } while index >= 0
            return value
        }
        let events: [[String: Any]] = (0..<5000).map {
            ["id": "message-" + letters($0), "ts": -1, "kind": $0 % 2 == 0 ? "user" : "assistant", "text": "A bounded conversation with `inline code`.", "truncated": false]
        }
        let envelope: [String: Any] = ["schema": "airship/v1", "ok": true, "command": "transcript", "host": "studio", "warnings": [Any](), "data": ["unit": "planner", "host": "studio", "runtime": "claude", "session_id": "synthetic-large", "events": events, "before": NSNull(), "cursor": "synthetic-5000"]]
        var data = try JSONSerialization.data(withJSONObject: envelope, options: [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes])
        data.append(10)
        try data.write(to: root.appendingPathComponent("app/Fixtures/transcript-5000.json"), options: .atomic)
    }
}
