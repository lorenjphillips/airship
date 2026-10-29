import XCTest
import AppKit
@testable import Airship

private final class FileDropCLI: CLIRunner, @unchecked Sendable {
    // Injected calls stay in memory; no CLI, feed, terminal or runtime is launched.
    let path: String? = nil
    var calls: [[String]] = []
    var timeouts: [TimeInterval?] = []
    var reply: Envelope = .success()
    var duringRun: (@MainActor () async -> Void)?
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(CLIArgs.full(args, host: host))
        timeouts.append(timeout)
        await duringRun?()
        return reply
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { .success() }
}

final class FileDropTests: XCTestCase {
    private let paths = ["/tmp/design notes.txt", "/tmp/source folder"]
    private var urls: [URL] { paths.map { URL(fileURLWithPath: $0) } }
    @MainActor private func store(local: Bool, mock: Bool = false) -> (AirshipStore, FileDropCLI, TermTarget) {
        let runner = FileDropCLI()
        // Injection disables durable drafts, notifications and recovery-file writes.
        let store = AirshipStore(env: mock ? ["AIRSHIP_MOCK": "1"] : [:], runner: runner)
        store.inventory = [InventoryHost(id: "studio", local: local)]
        let target = TermTarget(host: "studio", target: "worker", title: "worker")
        store.openTerminal(target.host, target.target)
        return (store, runner, target)
    }
    private func files() throws -> (root: URL, files: [URL], folder: URL) {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("airship-drop-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        addTeardownBlock { try FileManager.default.removeItem(at: root) }
        let files = ["design notes.txt", "source.swift"].map { root.appendingPathComponent($0) }
        for file in files { try Data("Synthetic attachment\n".utf8).write(to: file) }
        let folder = root.appendingPathComponent("source folder", isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        return (root, files, folder)
    }
    @MainActor private func observePaste(_ receive: @escaping (String?) -> Void) -> NSObjectProtocol {
        let observer = NotificationCenter.default.addObserver(forName: .airshipPasteTerminal, object: nil, queue: nil) { receive($0.object as? String) }
        addTeardownBlock { NotificationCenter.default.removeObserver(observer) }
        return observer
    }
    func testMentionsPreserveDraftAndPathBoundaries() {
        XCTAssertEqual(DropPaths.mentioning(paths, in: "Review"), "Review @\"/tmp/design notes.txt\" @\"/tmp/source folder\" ")
        XCTAssertEqual(DropPaths.mentioning(["/tmp/a\"b\nc"], in: ""), "@\"/tmp/a\\\"b\\nc\" ")
        XCTAssertEqual(DropPaths.mentioning(["/tmp/x"], in: "Draft\n"), "Draft\n@\"/tmp/x\" ")
        XCTAssertEqual(DropPaths.mentioning([], in: "Draft"), "Draft")
    }
    @MainActor func testChatFilesStageAttachmentsWithoutCLIOrPathMentions() async throws {
        let fixture = try files()
        for local in [true, false] {
            let (s, runner, target) = store(local: local)
            defer { s.shutdown() }
            s.chat.draft = "Review"
            var pasted: String?
            let observer = observePaste { pasted = $0 }
            defer { NotificationCenter.default.removeObserver(observer) }
            await s.insertFiles(fixture.files, target: target, destination: .chat)
            XCTAssertEqual(s.chat.draft, "Review")
            XCTAssertEqual(s.chat.draftAttachments.map(\.path), fixture.files.map(\.path))
            XCTAssertEqual(s.chat.draftAttachments.map(\.name), fixture.files.map(\.lastPathComponent))
            XCTAssertTrue(s.chat.draftAttachments.allSatisfy { $0.kind == "file" && $0.size == 21 })
            XCTAssertTrue(runner.calls.isEmpty, "Only Send may upload Chat attachments")
            XCTAssertNil(s.fileTransfers[target.id])
            XCTAssertNil(pasted)
        }
    }
    @MainActor func testChatFolderRejectionKeepsFilesDraftAndInlineRecovery() async throws {
        let fixture = try files()
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.chat.draft = "Preserve this"
        await s.insertFiles([fixture.files[0], fixture.folder], target: target, destination: .chat)
        XCTAssertEqual(s.chat.draft, "Preserve this")
        XCTAssertEqual(s.chat.draftAttachments.map(\.path), [fixture.files[0].path])
        XCTAssertEqual(s.chat.attachmentFailure?.error?.message, "Choose individual files")
        XCTAssertEqual(s.chat.attachmentFailure?.error?.hint, "Folders are never uploaded as chat attachments.")
        XCTAssertTrue(s.chat.attachmentCommand.contains("--attach"))
        XCTAssertTrue(runner.calls.isEmpty)
    }
    @MainActor func testChatAttachmentsBelongToOriginalUnitAfterSelectionChange() async throws {
        let fixture = try files()
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.chat.draft = "Original draft"
        s.openTerminal("studio", "other"); s.chat.draft = "Other unit"
        await s.insertFiles(fixture.files, target: target, destination: .chat)
        XCTAssertEqual(s.chat.draft, "Other unit")
        XCTAssertTrue(s.chat.draftAttachments.isEmpty)
        s.openTerminal(target.host, target.target)
        XCTAssertEqual(s.chat.draft, "Original draft")
        XCTAssertEqual(s.chat.draftAttachments.map(\.path), fixture.files.map(\.path))
        XCTAssertTrue(runner.calls.isEmpty)
    }
    @MainActor func testChatSendRetainsAttachmentsAndRecoveryOnOriginalUnitAfterFailure() async throws {
        let fixture = try files()
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.chat.draft = "Review"
        await s.insertFiles(fixture.files, target: target, destination: .chat)
        XCTAssertTrue(runner.calls.isEmpty)
        let originalAttachments = s.chat.draftAttachments
        runner.reply = .local("attachment_upload_failed", "Host unavailable", hint: "Reconnect the host.")
        runner.duringRun = {
            s.openTerminal("studio", "other"); s.chat.draft = "Other unit"
        }
        s.chat.send(target, store: s)
        for _ in 0..<1000 where s.chat.sending { await Task.yield() }
        XCTAssertFalse(s.chat.sending)
        let args = ["send", target.target, "--text", "Review"] + fixture.files.flatMap { ["--attach", $0.path] } + ["--queue"]
        XCTAssertEqual(runner.calls, [CLIArgs.full(args, host: target.host)])
        XCTAssertEqual(runner.timeouts, [660])
        XCTAssertEqual(s.chat.draft, "Other unit")
        XCTAssertTrue(s.chat.draftAttachments.isEmpty)
        XCTAssertNil(s.chat.sendFailure)
        s.openTerminal(target.host, target.target)
        XCTAssertEqual(s.chat.draft, "Review")
        XCTAssertEqual(s.chat.draftAttachments, originalAttachments)
        XCTAssertEqual(s.chat.sendFailure?.error?.message, "Host unavailable")
        XCTAssertEqual(s.chat.sendFailure?.error?.hint, "Reconnect the host.")
        XCTAssertEqual(s.chat.failedSendCommand, args)
    }
    @MainActor func testRemoteBatchUploadsBeforePastingReturnedTerminalPaths() async {
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.terminalModes[target.id] = true
        s.chat.draft = "Review"
        var pasted: String?
        _ = observePaste { pasted = $0 }
        runner.reply = .success(.object(["paths": .array([.string("/uploads/notes"), .string("/uploads/source")])]))
        runner.duringRun = {
            XCTAssertEqual(s.chat.draft, "Review")
            XCTAssertNil(pasted)
            XCTAssertTrue(s.fileTransfers[target.id]?.busy == true)
        }
        await s.insertFiles(urls, target: target, destination: .terminal)
        XCTAssertEqual(runner.calls, [CLIArgs.full(["upload"] + paths, host: target.host)])
        XCTAssertEqual(pasted, DropPaths.typed(["/uploads/notes", "/uploads/source"]))
        XCTAssertEqual(s.chat.draft, "Review")
        XCTAssertFalse(s.fileTransfers[target.id]?.busy == true)
    }
    @MainActor func testUnknownHostUsesUploadRatherThanLocalTerminalPaths() async {
        let (s, runner, target) = store(local: true)
        defer { s.shutdown() }
        s.inventory = []; s.terminalModes[target.id] = true
        var pasted: String?
        _ = observePaste { pasted = $0 }
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item")])]))
        await s.insertFiles([urls[0]], target: target, destination: .terminal)
        XCTAssertEqual(runner.calls, [CLIArgs.full(["upload", paths[0]], host: target.host)])
        XCTAssertEqual(pasted, DropPaths.typed(["/uploads/item"]))
        XCTAssertTrue(s.chat.draft.isEmpty)
    }
    @MainActor func testRemoteFailureKeepsDraftAndInlineRecovery() async {
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.terminalModes[target.id] = true
        var pasted: String?
        _ = observePaste { pasted = $0 }
        runner.reply = .local("unreachable", "Host unavailable", hint: "Reconnect the host.")
        s.chat.draft = "Preserve this"
        await s.insertFiles(urls, target: target, destination: .terminal)
        XCTAssertEqual(s.chat.draft, "Preserve this")
        XCTAssertNil(pasted)
        XCTAssertTrue(s.fileTransfers[target.id]?.failed == true)
        XCTAssertEqual(s.fileTransfers[target.id]?.message, "Host unavailable")
        XCTAssertEqual(s.fileTransfers[target.id]?.hint, "Reconnect the host.")
        XCTAssertEqual(s.fileTransfers[target.id]?.command, "airship " + Shell.join(CLIArgs.full(["upload"] + paths, host: target.host)))
    }
    @MainActor func testIncompleteOrEmptyRemotePathsNeverInsertLocalPaths() async {
        for returned in [[String](), ["/uploads/one"], ["/uploads/one", ""]] {
            let (s, runner, target) = store(local: false)
            defer { s.shutdown() }
            s.terminalModes[target.id] = true
            s.chat.draft = "Preserve this"
            var pasted: String?
            let observer = observePaste { pasted = $0 }
            defer { NotificationCenter.default.removeObserver(observer) }
            runner.reply = .success(.object(["paths": .array(returned.map(JSONValue.string))]))
            await s.insertFiles(urls, target: target, destination: .terminal)
            XCTAssertEqual(runner.calls.count, 1)
            XCTAssertEqual(s.chat.draft, "Preserve this")
            XCTAssertNil(pasted)
            XCTAssertTrue(s.fileTransfers[target.id]?.failed == true)
            XCTAssertNotNil(s.fileTransfers[target.id]?.hint)
            XCTAssertNotNil(s.fileTransfers[target.id]?.command)
        }
    }
    @MainActor func testSelectionChangeDuringUploadDoesNotInsertIntoAnotherUnit() async {
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.terminalModes[target.id] = true
        s.chat.draft = "Original draft"
        var pasted: String?
        _ = observePaste { pasted = $0 }
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item")])]))
        runner.duringRun = {
            s.openTerminal("studio", "other"); s.terminalModes[s.terminal!.id] = true
            s.chat.draft = "Other unit"
        }
        await s.insertFiles([urls[0]], target: target, destination: .terminal)
        XCTAssertNil(pasted)
        XCTAssertEqual(s.chat.draft, "Other unit")
        XCTAssertEqual(s.fileTransfers[target.id]?.command, "/uploads/item")
        XCTAssertEqual(s.fileTransfers[target.id]?.copyLabel, "Copy paths")
        s.openTerminal(target.host, target.target)
        XCTAssertEqual(s.chat.draft, "Original draft")
    }
    @MainActor func testTerminalUsesReturnedRemotePathsAndExistingPasteNotification() async {
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.terminalModes[target.id] = true
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item with spaces")])]))
        var pasted: String?
        _ = observePaste { pasted = $0 }
        await s.insertFiles([urls[0]], target: target, destination: .terminal)
        XCTAssertEqual(pasted, "/uploads/item\\ with\\ spaces ")
        XCTAssertTrue(s.chat.draft.isEmpty)
    }
    @MainActor func testModeChangeDuringUploadDoesNotPasteIntoHiddenTerminal() async {
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.terminalModes[target.id] = true
        var pasted: String?
        _ = observePaste { pasted = $0 }
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item")])]))
        runner.duringRun = { s.terminalModes[target.id] = false }
        await s.insertFiles([urls[0]], target: target, destination: .terminal)
        XCTAssertNil(pasted)
        XCTAssertTrue(s.chat.draft.isEmpty)
        XCTAssertEqual(s.fileTransfers[target.id]?.message, "Files ready for Terminal")
        XCTAssertEqual(s.fileTransfers[target.id]?.command, "/uploads/item")
        XCTAssertEqual(s.fileTransfers[target.id]?.copyLabel, "Copy paths")
    }
    @MainActor func testNonFileURLsNeverReachUploadOrDraft() async {
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        for destination: FileDestination in [.chat, .terminal] {
            await s.insertFiles([URL(string: "https://example.com/file")!], target: target, destination: destination)
        }
        XCTAssertTrue(runner.calls.isEmpty); XCTAssertTrue(s.chat.draft.isEmpty)
        XCTAssertTrue(s.chat.draftAttachments.isEmpty)
    }
    @MainActor func testLocalTerminalDropNeverUploads() async {
        let (s, runner, target) = store(local: true)
        defer { s.shutdown() }
        s.terminalModes[target.id] = true
        var pasted: String?
        _ = observePaste { pasted = $0 }
        await s.insertFiles(urls, target: target, destination: .terminal)
        XCTAssertTrue(runner.calls.isEmpty)
        XCTAssertEqual(pasted, DropPaths.typed(paths))
    }
    @MainActor func testSecondDropQueuesBehindAnUpload() async {
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.terminalModes[target.id] = true
        var pastes: [String] = []
        _ = observePaste { if let text = $0 { pastes.append(text) } }
        let finished = expectation(description: "Both Terminal drops pasted")
        finished.expectedFulfillmentCount = 2
        _ = observePaste { _ in finished.fulfill() }
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item")])]))
        runner.duringRun = {
            runner.duringRun = nil
            await s.insertFiles([self.urls[1]], target: target, destination: .terminal)
            XCTAssertEqual(s.queuedFileDrops[target.id]?.count, 1)
            XCTAssertEqual(runner.calls.count, 1)
            XCTAssertTrue(pastes.isEmpty)
        }
        await s.insertFiles([urls[0]], target: target, destination: .terminal)
        await fulfillment(of: [finished], timeout: 2)
        XCTAssertEqual(runner.calls, paths.map { CLIArgs.full(["upload", $0], host: target.host) })
        XCTAssertEqual(pastes, [DropPaths.typed(["/uploads/item"]), DropPaths.typed(["/uploads/item"])])
        XCTAssertTrue(s.chat.draft.isEmpty)
        XCTAssertTrue(s.queuedFileDrops[target.id]?.isEmpty == true)
    }
    @MainActor func testMockDropsNeverReadFilesUploadOrPaste() async {
        let (s, runner, target) = store(local: false, mock: true)
        defer { s.shutdown() }
        s.terminalModes[target.id] = true
        var pasted: String?
        _ = observePaste { pasted = $0 }
        await s.insertFiles(urls, target: target, destination: .chat)
        await s.insertFiles(urls, target: target, destination: .terminal)
        XCTAssertTrue(s.chat.draftAttachments.isEmpty)
        XCTAssertNil(s.chat.attachmentFailure)
        XCTAssertNil(s.fileTransfers[target.id])
        XCTAssertNil(pasted)
        XCTAssertTrue(runner.calls.isEmpty)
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
