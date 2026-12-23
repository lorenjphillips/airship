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
    }
}
