import XCTest
import AppKit
import CryptoKit
@testable import Airship

private final class FileDropCLI: CLIRunner, @unchecked Sendable {
    // Injected calls stay in memory; no CLI, feed, terminal or runtime is launched.
    let path: String? = nil
    var calls: [[String]] = []
    var timeouts: [TimeInterval?] = []
    var reply: Envelope = .success()
    var replies: [String: Envelope] = [:]
    var duringRun: (@MainActor () async -> Void)?
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(CLIArgs.full(args, host: host))
        timeouts.append(timeout)
        await duringRun?()
        return replies[args.first ?? ""] ?? reply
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
        store.frames["studio"] = HostStatus(id: "studio", units: [Unit(name: "worker", role: "agent", runtime: "stub", activity: "idle")])
        let target = TermTarget(host: "studio", target: "worker", title: "worker")
        store.openTerminal(target.host, target.target)
        return (store, runner, target)
    }
    private func files() throws -> (root: URL, files: [URL], folder: URL) {
        let root = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent("airship-drop-\(UUID().uuidString)")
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
        XCTAssertEqual(s.chat.attachmentCommand, ["help", "send"])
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
        let deadline = ContinuousClock.now + .seconds(5)
        while s.chat.isSending(target) && ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertFalse(s.chat.isSending(target))
        let args = ["upload"] + fixture.files.map(\.path)
        XCTAssertEqual(runner.calls, [CLIArgs.full(args, host: target.host)])
        XCTAssertEqual(runner.timeouts, [660])
        XCTAssertEqual(s.chat.draft, "Other unit")
        XCTAssertTrue(s.chat.draftAttachments.isEmpty)
        XCTAssertNil(s.chat.sendFailure)
        s.openTerminal(target.host, target.target)
        XCTAssertEqual(s.chat.draft, "Review")
        XCTAssertEqual(s.chat.draftAttachments, originalAttachments)
        XCTAssertEqual(s.chat.sendFailure?.error?.message, "Host unavailable")
        XCTAssertEqual(s.chat.sendFailure?.error?.hint, "Reconnect the host. No message was sent. Retry Send to upload again.")
        XCTAssertEqual(s.chat.failedSendCommand, args)
    }
    @MainActor func testRemoteBatchUploadsBeforePastingReturnedTerminalPaths() async {
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.terminalModes[target.id] = true
        s.chat.draft = "Review"
        var pasted: String?
        _ = observePaste { pasted = $0 }
        runner.reply = .success(.object(["paths": .array([.string("/uploads/notes with spaces"), .string("/uploads/source")])]))
        runner.duringRun = {
            XCTAssertEqual(s.chat.draft, "Review")
            XCTAssertNil(pasted)
            XCTAssertTrue(s.fileTransfers[target.id]?.busy == true)
        }
        await s.insertFiles(urls, target: target, destination: .terminal)
        XCTAssertEqual(runner.calls, [CLIArgs.full(["upload"] + paths, host: target.host)])
        XCTAssertEqual(pasted, "/uploads/notes\\ with\\ spaces /uploads/source ")
        XCTAssertEqual(s.chat.draft, "Review")
        XCTAssertFalse(s.fileTransfers[target.id]?.busy == true)
    }
    @MainActor func testRemoteChatSendUploadsFilesAndRangesWithVerifiedDescriptors() async throws {
        let fixture = try files()
        for range in [false, true] {
            let (s, runner, target) = store(local: false)
            defer { s.shutdown() }
            let text = "  Exact text\nwith whitespace  "
            s.chat.draft = text
            await s.insertFiles(fixture.files, target: target, destination: .chat)
            if range { s.chat.draftAttachments[0].lineStart = 1; s.chat.draftAttachments[0].lineEnd = 1 }
            let attachments = s.chat.draftAttachments
            XCTAssertTrue(runner.calls.isEmpty)
            runner.replies["upload"] = .success(.object(["host": .string(target.host), "dir": .string("/uploads/batch"), "paths": .array([.string("/uploads/batch/first.txt"), .string("/uploads/batch/second.swift")])]))
            runner.replies["send"] = .success(.object(["result": .string("queued"), "message_id": .string("message"), "operation_id": .string("operation")]))
            s.chat.send(target, store: s)
            let deadline = ContinuousClock.now + .seconds(5)
            while s.chat.isSending(target) && ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(10)) }
            XCTAssertFalse(s.chat.isSending(target))
            XCTAssertEqual(runner.calls.count, 2)
            XCTAssertEqual(runner.calls.first, CLIArgs.full(["upload"] + fixture.files.map(\.path), host: target.host))
            let send = try XCTUnwrap(runner.calls.last)
            XCTAssertEqual(send.first, "send")
            XCTAssertTrue(send.contains(text)); XCTAssertTrue(send.contains("--queue"))
            XCTAssertFalse(send.contains("--attach")); XCTAssertFalse(send.contains("--attach-range"))
            let descriptors = try send.indices.filter { send[$0] == "--attachment" }.map { try JSONDecoder().decode(JSONValue.self, from: Data(send[$0 + 1].utf8)) }
            XCTAssertEqual(descriptors.count, 2)
            for (index, descriptor) in descriptors.enumerated() {
                XCTAssertEqual(descriptor["host"]?.string, target.host)
                XCTAssertEqual(descriptor["name"]?.string, attachments[index].name)
                XCTAssertEqual(descriptor["size"]?.number, 21)
                XCTAssertEqual(descriptor["sha256"]?.string, SHA256.hash(data: try Data(contentsOf: fixture.files[index])).map { String(format: "%02x", $0) }.joined())
                XCTAssertEqual(descriptor["delivery"]?.string, "host_reference")
                XCTAssertEqual(descriptor["line_start"]?.number, attachments[index].lineStart.map(Double.init))
                XCTAssertEqual(descriptor["line_end"]?.number, attachments[index].lineEnd.map(Double.init))
            }
            XCTAssertEqual(s.chat.inputs.last?.phase, .queued)
            XCTAssertEqual(s.chat.inputs.last?.attachments, attachments)
            XCTAssertTrue(s.chat.draft.isEmpty); XCTAssertTrue(s.chat.draftAttachments.isEmpty)
            XCTAssertTrue(s.chat.history.items.isEmpty)
        }
    }
    @MainActor func testRemoteChatSendFailureAfterUploadPreservesOriginalInput() async throws {
        let fixture = try files()
        for uncertain in [false, true] {
            let (s, runner, target) = store(local: false)
            defer { s.shutdown() }
            s.chat.draft = "Exact original"
            await s.insertFiles([fixture.files[0]], target: target, destination: .chat)
            let original = s.chat.draftAttachments
            runner.replies["upload"] = .success(.object(["host": .string(target.host), "dir": .string("/uploads/batch"), "paths": .array([.string("/uploads/batch/file.txt")])]))
            runner.replies["send"] = .local(uncertain ? "operation_outcome_unknown" : "attachment_changed", "Send failed")
            s.chat.send(target, store: s)
            let deadline = ContinuousClock.now + .seconds(5)
            while s.chat.isSending(target) && ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(10)) }
            XCTAssertFalse(s.chat.isSending(target)); XCTAssertEqual(runner.calls.count, 2)
            XCTAssertEqual(s.chat.inputs.last?.text, "Exact original"); XCTAssertEqual(s.chat.inputs.last?.attachments, original)
            XCTAssertEqual(s.chat.inputs.last?.phase, uncertain ? .unknown : .notAttempted)
            XCTAssertEqual(s.chat.draft, uncertain ? "" : "Exact original")
            XCTAssertEqual(s.chat.draftAttachments, uncertain ? [] : original)
            XCTAssertTrue(s.chat.failedSendCommand.contains("--attachment"))
            if uncertain {
                s.chat.draft = "Next edit"; s.chat.send(target, store: s)
                XCTAssertFalse(s.chat.canSubmit(target, store: s)); XCTAssertEqual(runner.calls.count, 2)
            }
        }
    }
    @MainActor func testLocalChatAttachmentsKeepNativePathArguments() async throws {
        let fixture = try files()
        let (s, runner, target) = store(local: true)
        defer { s.shutdown() }
        s.chat.draft = "Local exact text"
        await s.insertFiles(fixture.files, target: target, destination: .chat)
        s.chat.draftAttachments[0].lineStart = 1; s.chat.draftAttachments[0].lineEnd = 1
        runner.reply = .success(.object(["result": .string("queued"), "message_id": .string("local-message")]))
        s.chat.send(target, store: s)
        let deadline = ContinuousClock.now + .seconds(5)
        while s.chat.isSending(target) && ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertFalse(s.chat.isSending(target))
        XCTAssertEqual(runner.calls, [CLIArgs.full(["send", target.target, "--text", "Local exact text", "--attach-range", fixture.files[0].path + ":1:1", "--attach", fixture.files[1].path, "--queue"], host: target.host)])
        XCTAssertEqual(s.chat.inputs.last?.phase, .queued)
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
