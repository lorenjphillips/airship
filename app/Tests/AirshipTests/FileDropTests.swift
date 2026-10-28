import XCTest
import AppKit
@testable import Airship

private final class FileDropCLI: CLIRunner, @unchecked Sendable {
    let path: String? = "/mock/airship"
    var calls: [[String]] = []
    var reply: Envelope = .success()
    var duringRun: (@MainActor () async -> Void)?
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(CLIArgs.full(args, host: host))
        await duringRun?()
        return reply
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { .success() }
}

final class FileDropTests: XCTestCase {
    private let paths = ["/tmp/design notes.txt", "/tmp/source folder"]
    private var urls: [URL] { paths.map { URL(fileURLWithPath: $0) } }
    @MainActor private func store(local: Bool) -> (AirshipStore, FileDropCLI, TermTarget) {
        let runner = FileDropCLI()
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: runner)
        store.inventory = [InventoryHost(id: "studio", local: local)]
        let target = TermTarget(host: "studio", target: "worker", title: "worker")
        store.openTerminal(target.host, target.target)
        return (store, runner, target)
    }
    func testMentionsPreserveDraftAndPathBoundaries() {
        XCTAssertEqual(DropPaths.mentioning(paths, in: "Review"), "Review @\"/tmp/design notes.txt\" @\"/tmp/source folder\" ")
        XCTAssertEqual(DropPaths.mentioning(["/tmp/a\"b\nc"], in: ""), "@\"/tmp/a\\\"b\\nc\" ")
        XCTAssertEqual(DropPaths.mentioning(["/tmp/x"], in: "Draft\n"), "Draft\n@\"/tmp/x\" ")
        XCTAssertEqual(DropPaths.mentioning([], in: "Draft"), "Draft")
    }
    @MainActor func testLocalFilesAndFoldersBecomeDraftMentionsWithoutCLI() async {
        let (s, runner, target) = store(local: true)
        s.chat.draft = "Review"
        await s.insertFiles(urls, target: target, destination: .chat)
        XCTAssertEqual(s.chat.draft, DropPaths.mentioning(paths, in: "Review"))
        XCTAssertTrue(runner.calls.isEmpty)
        XCTAssertEqual(s.fileTransfers[target.id]?.message, "2 items added to message")
        s.shutdown()
    }
    @MainActor func testRemoteBatchUploadsBeforeInsertingReturnedPaths() async {
        let (s, runner, target) = store(local: false)
        runner.reply = .success(.object(["paths": .array([.string("/uploads/notes"), .string("/uploads/source")])]))
        s.chat.draft = "Review"
        runner.duringRun = {
            XCTAssertEqual(s.chat.draft, "Review")
            XCTAssertTrue(s.fileTransfers[target.id]?.busy == true)
        }
        await s.insertFiles(urls, target: target, destination: .chat)
        XCTAssertEqual(runner.calls, [CLIArgs.full(["upload"] + paths, host: target.host)])
        XCTAssertEqual(s.chat.draft, "Review @\"/uploads/notes\" @\"/uploads/source\" ")
        XCTAssertFalse(s.fileTransfers[target.id]?.busy == true)
        s.shutdown()
    }
    @MainActor func testUnknownHostUsesUploadRatherThanLocalPaths() async {
        let (s, runner, target) = store(local: true)
        s.inventory = []
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item")])]))
        await s.insertFiles([urls[0]], target: target, destination: .chat)
        XCTAssertEqual(runner.calls.count, 1)
        XCTAssertEqual(s.chat.draft, "@\"/uploads/item\" ")
        s.shutdown()
    }
    @MainActor func testRemoteFailureKeepsDraftAndInlineRecovery() async {
        let (s, runner, target) = store(local: false)
        runner.reply = .local("unreachable", "Host unavailable", hint: "Reconnect the host.")
        s.chat.draft = "Preserve this"
        await s.insertFiles(urls, target: target, destination: .chat)
        XCTAssertEqual(s.chat.draft, "Preserve this")
        XCTAssertTrue(s.fileTransfers[target.id]?.failed == true)
        XCTAssertEqual(s.fileTransfers[target.id]?.message, "Host unavailable")
        XCTAssertEqual(s.fileTransfers[target.id]?.hint, "Reconnect the host.")
        XCTAssertTrue(s.fileTransfers[target.id]?.command?.contains("upload") == true)
        s.shutdown()
    }
    @MainActor func testIncompleteOrEmptyRemotePathsNeverInsertLocalPaths() async {
        for returned in [[String](), ["/uploads/one"], ["/uploads/one", ""]] {
            let (s, runner, target) = store(local: false)
            runner.reply = .success(.object(["paths": .array(returned.map(JSONValue.string))]))
            await s.insertFiles(urls, target: target, destination: .chat)
            XCTAssertTrue(s.chat.draft.isEmpty)
            XCTAssertTrue(s.fileTransfers[target.id]?.failed == true)
            XCTAssertNotNil(s.fileTransfers[target.id]?.command)
            s.shutdown()
        }
    }
    @MainActor func testSelectionChangeDuringUploadDoesNotInsertIntoAnotherUnit() async {
        let (s, runner, target) = store(local: false)
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item")])]))
        runner.duringRun = { s.openTerminal("studio", "other"); s.chat.draft = "Other unit" }
        await s.insertFiles([urls[0]], target: target, destination: .chat)
        XCTAssertEqual(s.chat.draft, "Other unit")
        XCTAssertEqual(s.fileTransfers[target.id]?.command, "/uploads/item")
        s.shutdown()
    }
    @MainActor func testTerminalUsesReturnedRemotePathsAndExistingPasteNotification() async {
        let (s, runner, target) = store(local: false)
        s.terminalModes[target.id] = true
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item with spaces")])]))
        var pasted: String?
        let observer = NotificationCenter.default.addObserver(forName: .airshipPasteTerminal, object: nil, queue: nil) { pasted = $0.object as? String }
        defer { NotificationCenter.default.removeObserver(observer) }
        await s.insertFiles([urls[0]], target: target, destination: .terminal)
        XCTAssertEqual(pasted, "/uploads/item\\ with\\ spaces ")
        XCTAssertTrue(s.chat.draft.isEmpty)
        s.shutdown()
    }
    @MainActor func testModeChangeDuringUploadDoesNotPasteIntoHiddenTerminal() async {
        let (s, runner, target) = store(local: false)
        s.terminalModes[target.id] = true
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item")])]))
        runner.duringRun = { s.terminalModes[target.id] = false }
        await s.insertFiles([urls[0]], target: target, destination: .terminal)
        XCTAssertTrue(s.chat.draft.isEmpty)
        XCTAssertEqual(s.fileTransfers[target.id]?.message, "Files ready for Terminal")
        XCTAssertEqual(s.fileTransfers[target.id]?.command, "/uploads/item")
        s.shutdown()
    }
    @MainActor func testNonFileURLsNeverReachUploadOrDraft() async {
        let (s, runner, target) = store(local: false)
        await s.insertFiles([URL(string: "https://example.com/file")!], target: target, destination: .chat)
        XCTAssertTrue(runner.calls.isEmpty); XCTAssertTrue(s.chat.draft.isEmpty)
        s.shutdown()
    }
    @MainActor func testLocalTerminalDropNeverUploads() async {
        let (s, runner, target) = store(local: true)
        s.terminalModes[target.id] = true
        var pasted: String?
        let observer = NotificationCenter.default.addObserver(forName: .airshipPasteTerminal, object: nil, queue: nil) { pasted = $0.object as? String }
        defer { NotificationCenter.default.removeObserver(observer) }
        await s.insertFiles(urls, target: target, destination: .terminal)
        XCTAssertTrue(runner.calls.isEmpty)
        XCTAssertEqual(pasted, DropPaths.typed(paths))
        s.shutdown()
    }
    @MainActor func testSecondDropQueuesBehindAnUpload() async {
        let (s, runner, target) = store(local: false)
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item")])]))
        runner.duringRun = {
            runner.duringRun = nil
            await s.insertFiles([self.urls[1]], target: target, destination: .chat)
            XCTAssertEqual(s.queuedFileDrops[target.id]?.count, 1)
        }
        await s.insertFiles([urls[0]], target: target, destination: .chat)
        for _ in 0..<100 where s.chat.draft != "@\"/uploads/item\" @\"/uploads/item\" " { await Task.yield() }
        XCTAssertEqual(runner.calls.count, 2)
        XCTAssertEqual(s.chat.draft, "@\"/uploads/item\" @\"/uploads/item\" ")
        s.shutdown()
    }
    func testExplorerMultiSelectionAndFinderProvidersDecodeInOrder() async {
        let batch = FileDropProviders.provider(path: paths[0], selection: Set(paths))
        let decoded = await FileDropProviders.urls(from: [batch])
        XCTAssertEqual(decoded.map(\.path), paths.sorted())
        let finder = urls.map { NSItemProvider(object: $0 as NSURL) }
        let external = await FileDropProviders.urls(from: finder + [finder[0]])
        XCTAssertEqual(external.map(\.path), paths)
    }
}
