import XCTest
@testable import Airship

final class ProviderTests: XCTestCase {
    func testModelSelectionPreservesProviderAndLegacyPreferences() throws {
        let legacy = try JSONDecoder().decode(ModelSelection.self, from: Data(#"{"model":"example-model"}"#.utf8))
        XCTAssertEqual(legacy.provider, "")
        let selected = ModelSelection(model: "example-model", provider: "endpoint")
        XCTAssertEqual(selected.flags, ["--model", "example-model", "--provider", "endpoint"])
        XCTAssertEqual(try JSONDecoder().decode(ModelSelection.self, from: JSONEncoder().encode(selected)), selected)
        XCTAssertEqual(ModelSelection(model: "example-model").changedFlags(from: selected), ["--provider", ""])
    }

    func testProviderFixturesAndDuplicateModelNames() throws {
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        for name in ["providers-empty", "providers-configured", "providers-test-failed", "providers-models-loaded"] {
            let data = try Data(contentsOf: root.appendingPathComponent("Fixtures/" + name + ".json"))
            let result = try JSONDecoder().decode(Envelope.self, from: data)
            XCTAssertEqual(result.succeeded, name != "providers-test-failed")
        }
        let data = Data(#"[{"id":"same-model","provider":"first"},{"id":"same-model","provider":"second"}]"#.utf8)
        let models = try JSONDecoder().decode([ModelEntry].self, from: data)
        XCTAssertNotEqual(models[0].provider, models[1].provider)
    }

    func testProviderArgumentsCannotBecomeGlobalFlags() {
        let arguments = CLIArgs.full(["providers", "add", "endpoint", "--name", "--host", "--base-url", "https://host.example/v1", "--stdin"], host: "box-a")
        XCTAssertTrue(arguments.contains("--name=--host"))
        XCTAssertEqual(arguments.suffix(3), ["--host", "box-a", "--json"])
    }
}
