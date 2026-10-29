import XCTest
@testable import Airship

final class ComposerCommandsTests: XCTestCase {
    func testFuzzyAndExactOrdering() {
        let rows: [ComposerCommand] = [.init(name: "review-changes", description: "Review"), .init(name: "review", description: "Review")]
        XCTAssertEqual(ComposerMatch.filter(rows, "review").map(\.name), ["review", "review-changes"])
        XCTAssertEqual(ComposerMatch.filter(rows, "rvch").map(\.name), ["review-changes"])
        XCTAssertNil(ComposerMatch.query("prose /review"))
        XCTAssertNil(ComposerMatch.query("/review path"))
    }
    func testNativeInvocationPreservesArguments() {
        let skill = ComposerCommand(name: "check", description: "Check", invocation: "$check")
        XCTAssertEqual(ComposerMatch.nativeText("/check  FILE=\"a b\"\nmore", command: skill), "$check  FILE=\"a b\"\nmore")
    }
    @MainActor func testDiscoveryAndInvalidation() async {
        let cli = MockCLI(fixtures: nil)
        cli.useChatResponse("unit-commands", .success(.object(["commands": .array([
            .object(["name": .string("review"), "behavior": .string("send")])
        ])])))
        let store = AirshipStore(env: [:], runner: cli)
        let commands = ComposerCommands()
        let target = TermTarget(host: "box-a", target: "planner", title: "planner")
        await commands.load(target, identity: "first", store: store)
        XCTAssertFalse(commands.loading)
        XCTAssertTrue(commands.isReady(for: "first"))
        XCTAssertFalse(commands.isReady(for: "other-runtime"))
        XCTAssertEqual(commands.rows.map(\.name), ["review"])
        commands.invalidate("changed-cwd")
        XCTAssertTrue(commands.rows.isEmpty)
        XCTAssertFalse(commands.ready)
        cli.useChatResponse("unit-commands", .local("unreachable", "Host unavailable", hint: "Retry discovery"))
        await commands.load(target, identity: "changed-cwd", store: store)
        XCTAssertNotNil(commands.failure)
        XCTAssertFalse(commands.ready)
    }
}
