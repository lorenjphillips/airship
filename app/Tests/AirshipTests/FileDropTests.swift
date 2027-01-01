import XCTest
import AppKit
import CryptoKit
@testable import Airship

private final class FileDropCLI: CLIRunner, @unchecked Sendable {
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
    private lazy var paths: [String] = {
        do {
            let fixture = try files()
            return [fixture.files[0].path, fixture.folder.path]
        } catch {
            XCTFail("Could not create drop fixtures: \(error)")
            return []
        }
    }()
    private var urls: [URL] { paths.map { URL(fileURLWithPath: $0) } }
    @MainActor private func store(local: Bool, mock: Bool = false) -> (AirshipStore, FileDropCLI, TermTarget) {
        let runner = FileDropCLI()
        let store = AirshipStore(env: mock ? ["AIRSHIP_MOCK": "1"] : [:], runner: runner)
        store.inventory = [InventoryHost(id: "studio", local: local)]
        store.frames["studio"] = HostStatus(id: "studio", units: [unit(revision: 1), Unit(name: "other", role: "agent", runtime: "stub", activity: "idle")])
        let target = TermTarget(host: "studio", target: "worker", title: "worker")
        store.openTerminal(target.host, target.target)
        return (store, runner, target)
    }
    private func unit(revision: UInt64) -> Airship.Unit {
        var unit = Unit(name: "worker", role: "agent", runtime: "stub", activity: "idle")
        unit.unit_id = "unit-worker"; unit.launch_id = "launch-1"; unit.conversation_revision = revision
        return unit
    }
    @MainActor private func drop(_ urls: [URL], on target: TermTarget, _ s: AirshipStore, chat: Bool? = nil) async {
        if let chat { s.terminalModes[target.id] = !chat }
        s.dropFiles(DroppedFiles(urls: urls), on: target)
        await settle(s, target)
    }
    @MainActor private func settle(_ s: AirshipStore, _ target: TermTarget) async {
        let deadline = ContinuousClock.now + .seconds(5)
        repeat { try? await Task.sleep(for: .milliseconds(5)) } while (s.fileTransfers[target.id]?.busy == true || s.chat.preparingAttachments) && ContinuousClock.now < deadline
        XCTAssertFalse(s.fileTransfers[target.id]?.busy == true)
    }
    private func board(_ fill: (NSPasteboard) -> Void) -> NSPasteboard {
        let board = NSPasteboard.withUniqueName()
        addTeardownBlock { board.releaseGlobally() }
        board.clearContents(); fill(board)
        return board
    }
    private func files() throws -> (root: URL, files: [URL], folder: URL) {
        let base = ProcessInfo.processInfo.environment["AIRSHIP_CHECK_BUILD"] ?? FileManager.default.currentDirectoryPath
        let root = URL(fileURLWithPath: base, isDirectory: true).appendingPathComponent("airship-drop-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        addTeardownBlock { try FileManager.default.removeItem(at: root) }
        let files = ["design notes.txt", "source.swift"].map { root.appendingPathComponent($0) }
        for file in files { try Data("Synthetic attachment\n".utf8).write(to: file) }
        let folder = root.appendingPathComponent("source folder", isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        return (root, files, folder)
    }
    @MainActor private func mount(_ store: AirshipStore, _ target: TermTarget, receive: @escaping @MainActor (String) -> Void) {
        let surface = TerminalDropSurface(attachment: store.terminalAttachment(target)) { text in
            receive(text)
            return true
        }
        store.fileDrops.surface = { $0 == target.id ? surface : nil }
    }
    @MainActor func testChatFilesStageAttachmentsWithoutCLIOrPathMentions() async throws {
        let fixture = try files()
        for local in [true, false] {
            let (s, runner, target) = store(local: local)
            defer { s.shutdown() }
            s.chat.draft = "Review"
            var pasted: String?
            mount(s, target) { pasted = $0 }
            await drop(fixture.files, on: target, s, chat: true)
            XCTAssertEqual(s.chat.draft, "Review")
            XCTAssertEqual(s.chat.draftAttachments.map(\.path), fixture.files.map(\.path))
            XCTAssertEqual(s.chat.draftAttachments.map(\.name), fixture.files.map(\.lastPathComponent))
            XCTAssertTrue(s.chat.draftAttachments.allSatisfy { $0.kind == "file" && $0.size == 21 })
            XCTAssertTrue(runner.calls.isEmpty, "Only Send may upload Chat attachments")
            XCTAssertNil(s.fileTransfers[target.id])
            XCTAssertNil(pasted)
        }
    }
    @MainActor func testChatFolderIsRejectedOnRemoteHostsAndTypedAsPathOnThisMac() async throws {
        let fixture = try files()
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.chat.draft = "Preserve this"
        await drop([fixture.files[0], fixture.folder], on: target, s, chat: true)
        XCTAssertEqual(s.chat.draft, "Preserve this")
        XCTAssertEqual(s.chat.draftAttachments.map(\.path), [fixture.files[0].path])
        XCTAssertEqual(s.chat.attachmentFailure?.error?.message, "Choose individual files")
        XCTAssertEqual(s.chat.attachmentCommand, ["help", "send"])
        XCTAssertTrue(runner.calls.isEmpty)
        let (local, localRunner, localTarget) = store(local: true)
        defer { local.shutdown() }
        local.chat.draft = "Look in"
        await drop([fixture.files[0], fixture.folder], on: localTarget, local, chat: true)
        XCTAssertEqual(local.chat.draft, "Look in " + DropPaths.typed([fixture.folder.path]))
        XCTAssertEqual(local.chat.draftAttachments.map(\.path), [fixture.files[0].path])
        XCTAssertNil(local.chat.attachmentFailure)
        XCTAssertTrue(localRunner.calls.isEmpty)
    }
    @MainActor func testDropsOnlyReachTheThreadShowingAtDropTime() async throws {
        let fixture = try files()
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.terminalModes[target.id] = false
        s.chat.draft = "Original draft"
        s.openTerminal("studio", "other"); s.terminalModes[s.terminal!.id] = false; s.chat.draft = "Other unit"
        XCTAssertFalse(s.acceptsFileDrop(target))
        s.dropFiles(DroppedFiles(urls: fixture.files), on: target)
        await settle(s, target)
        XCTAssertEqual(s.chat.draft, "Other unit")
        XCTAssertTrue(s.chat.draftAttachments.isEmpty)
        s.openTerminal(target.host, target.target)
        XCTAssertEqual(s.chat.draft, "Original draft")
        XCTAssertTrue(s.chat.draftAttachments.isEmpty)
        XCTAssertTrue(runner.calls.isEmpty)
    }
    @MainActor func testChatSendRetainsAttachmentsAndRecoveryOnOriginalUnitAfterFailure() async throws {
        let fixture = try files()
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.chat.draft = "Review"
        await drop(fixture.files, on: target, s, chat: true)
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
        mount(s, target) { pasted = $0 }
        runner.reply = .success(.object(["paths": .array([.string("/uploads/notes with spaces"), .string("/uploads/source")])]))
        runner.duringRun = {
            XCTAssertEqual(s.chat.draft, "Review")
            XCTAssertNil(pasted)
            XCTAssertTrue(s.fileTransfers[target.id]?.busy == true)
        }
        await drop(urls, on: target, s, chat: false)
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
            await drop(fixture.files, on: target, s, chat: true)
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
            await drop([fixture.files[0]], on: target, s, chat: true)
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
        await drop(fixture.files, on: target, s, chat: true)
        s.chat.draftAttachments[0].lineStart = 1; s.chat.draftAttachments[0].lineEnd = 1
        runner.reply = .success(.object(["result": .string("queued"), "message_id": .string("local-message")]))
        s.chat.send(target, store: s)
        let deadline = ContinuousClock.now + .seconds(5)
        while s.chat.isSending(target) && ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertFalse(s.chat.isSending(target))
        XCTAssertEqual(runner.calls, [CLIArgs.full(["send", "unit-worker", "--text", "Local exact text", "--launch-id", "launch-1", "--conversation-revision", "1", "--attach-range", fixture.files[0].path + ":1:1", "--attach", fixture.files[1].path, "--queue"], host: target.host)])
        XCTAssertEqual(s.chat.inputs.last?.phase, .queued)
    }
    @MainActor func testUnknownHostUsesUploadRatherThanLocalTerminalPaths() async {
        let (s, runner, target) = store(local: true)
        defer { s.shutdown() }
        s.inventory = []; s.terminalModes[target.id] = true
        var pasted: String?
        mount(s, target) { pasted = $0 }
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item")])]))
        await drop([urls[0]], on: target, s, chat: false)
        XCTAssertEqual(runner.calls, [CLIArgs.full(["upload", paths[0]], host: target.host)])
        XCTAssertEqual(pasted, DropPaths.typed(["/uploads/item"]))
        XCTAssertTrue(s.chat.draft.isEmpty)
    }
    @MainActor func testRemoteFailureKeepsDraftAndInlineRecovery() async {
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.terminalModes[target.id] = true
        var pasted: String?
        mount(s, target) { pasted = $0 }
        runner.reply = .local("unreachable", "Host unavailable", hint: "Reconnect the host.")
        s.chat.draft = "Preserve this"
        await drop(urls, on: target, s, chat: false)
        XCTAssertEqual(s.chat.draft, "Preserve this")
        XCTAssertNil(pasted)
        XCTAssertTrue(s.fileTransfers[target.id]?.failed == true)
        XCTAssertEqual(s.fileTransfers[target.id]?.message, "Host unavailable")
        XCTAssertEqual(s.fileTransfers[target.id]?.hint, "Reconnect the host.")
        XCTAssertEqual(s.fileTransfers[target.id]?.command, "airship " + Shell.join(CLIArgs.full(["upload"] + paths, host: target.host)))
    }
    @MainActor func testIncompleteOrEmptyRemotePathsNeverInsertLocalPaths() async {
        for returned in [[String](), ["/uploads/one"], ["/uploads/one", ""], ["/uploads/one", "/uploads/two\rnext"]] {
            let (s, runner, target) = store(local: false)
            defer { s.shutdown() }
            s.terminalModes[target.id] = true
            s.chat.draft = "Preserve this"
            var pasted: String?
            mount(s, target) { pasted = $0 }
            runner.reply = .success(.object(["paths": .array(returned.map(JSONValue.string))]))
            await drop(urls, on: target, s, chat: false)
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
        mount(s, target) { pasted = $0 }
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item")])]))
        runner.duringRun = {
            s.openTerminal("studio", "other"); s.terminalModes[s.terminal!.id] = true
            s.chat.draft = "Other unit"
        }
        await drop([urls[0]], on: target, s, chat: false)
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
        mount(s, target) { pasted = $0 }
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item")])]))
        runner.duringRun = { s.terminalModes[target.id] = false }
        await drop([urls[0]], on: target, s, chat: false)
        XCTAssertNil(pasted)
        XCTAssertTrue(s.chat.draft.isEmpty)
        XCTAssertTrue(s.fileTransfers[target.id]?.failed == true)
        XCTAssertEqual(s.fileTransfers[target.id]?.command, "/uploads/item")
        XCTAssertEqual(s.fileTransfers[target.id]?.copyLabel, "Copy paths")
    }
    @MainActor func testDecoderReadsSelectionThenFileURLsThenImagesAndIgnoresEverythingElse() throws {
        let selection = board { board in
            board.declareTypes([FileDropDecoder.selectionType, .fileURL], owner: nil)
            board.setData(try? JSONEncoder().encode(self.paths + ["relative/path"]), forType: FileDropDecoder.selectionType)
            board.setString(self.urls[1].absoluteString, forType: .fileURL)
        }
        XCTAssertTrue(FileDropDecoder.accepts(selection))
        XCTAssertEqual(FileDropDecoder.read(selection), DroppedFiles(urls: urls))
        let finder = board { $0.writeObjects([self.urls[1], self.urls[0], self.urls[1]] as [NSURL]) }
        XCTAssertEqual(FileDropDecoder.read(finder).urls.map(\.path), [paths[1], paths[0]])
        let png = Data([137, 80, 78, 71])
        let image = board { $0.setData(png, forType: .png) }
        XCTAssertEqual(FileDropDecoder.read(image), DroppedFiles(images: [png]))
        let bitmap = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 2, pixelsHigh: 2, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0))
        let tiffBytes = bitmap.tiffRepresentation
        let tiff = board { $0.setData(tiffBytes, forType: .tiff) }
        XCTAssertEqual(FileDropDecoder.read(tiff).images, [tiffBytes])
        for other in [board { $0.setString("plain text", forType: .string) }, board { $0.writeObjects([URL(string: "https://example.com/file")! as NSURL]) }] {
            XCTAssertFalse(FileDropDecoder.accepts(other))
            XCTAssertTrue(FileDropDecoder.read(other).isEmpty)
        }
        let provider = FileDropDecoder.provider(path: paths[0], selection: Set(paths))
        XCTAssertTrue(provider.hasItemConformingToTypeIdentifier(FileDropDecoder.selectionType.rawValue))
        XCTAssertTrue(provider.canLoadObject(ofClass: URL.self))
    }
    @MainActor func testLocalTerminalDropNeverUploads() async {
        let (s, runner, target) = store(local: true)
        defer { s.shutdown() }
        s.terminalModes[target.id] = true
        var pasted: String?
        mount(s, target) { pasted = $0 }
        await drop(urls, on: target, s, chat: false)
        XCTAssertTrue(runner.calls.isEmpty)
        XCTAssertEqual(pasted, DropPaths.typed(paths))
    }
    @MainActor func testMissingMountTimesOutWithCopyableLocalPaths() async {
        let (s, runner, target) = store(local: true)
        defer { s.shutdown() }
        s.terminalModes[target.id] = true
        s.fileDrops.waitForMount = { await Task.yield() }
        s.dropFiles(DroppedFiles(urls: urls), on: target)
        XCTAssertTrue(s.fileTransfers[target.id]?.busy == true)
        await settle(s, target)
        XCTAssertTrue(s.fileTransfers[target.id]?.failed == true)
        XCTAssertEqual(s.fileTransfers[target.id]?.command, Shell.join(paths))
        XCTAssertEqual(s.fileTransfers[target.id]?.copyLabel, "Copy paths")
        XCTAssertTrue(runner.calls.isEmpty)
    }
    @MainActor func testMountWaitCannotFollowSelectionOrProcessChanges() async {
        for change in ["switch back", "mode back", "unit", "launch", "reconnect", "surface", "ended", "hidden"] {
            let (s, runner, target) = store(local: true)
            defer { s.shutdown() }
            s.terminalModes[target.id] = true
            var surface = TerminalDropSurface(attachment: s.terminalAttachment(target), ready: false) { _ in
                XCTFail("Pasted after change: " + change)
                return true
            }
            s.fileDrops.surface = { _ in surface }
            s.fileDrops.waitForMount = { [unowned s] in
                switch change {
                case "switch back":
                    s.openTerminal("studio", "other")
                    s.openTerminal(target.host, target.target)
                case "mode back":
                    s.terminalModes[target.id] = false
                    s.terminalModes[target.id] = true
                case "unit": s.frames[target.host]?.units?[0].unit_id = "other-unit"
                case "launch": s.frames[target.host]?.units?[0].launch_id = "new-launch"
                case "reconnect": s.reconnectTerminal()
                case "surface": surface.id = UUID()
                case "ended": surface.ended = true
                default: s.chatVisible = false
                }
                surface.ready = true
            }
            await drop(urls, on: target, s)
            XCTAssertTrue(s.fileTransfers[target.id]?.failed == true, change)
            XCTAssertEqual(s.fileTransfers[target.id]?.command, Shell.join(paths), change)
            XCTAssertTrue(runner.calls.isEmpty)
        }
    }
    @MainActor func testWrongMountedAttachmentNeverReceivesPaths() async {
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        var stale = unit(revision: 1)
        stale.launch_id = "earlier-launch"
        let surface = TerminalDropSurface(attachment: TerminalAttachment(target: target, unit: stale)) { _ in
            XCTFail("Pasted into the cached terminal for an earlier launch")
            return true
        }
        s.fileDrops.surface = { _ in surface }
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item")])]))
        await drop([urls[0]], on: target, s, chat: false)
        XCTAssertTrue(s.fileTransfers[target.id]?.failed == true)
        XCTAssertEqual(s.fileTransfers[target.id]?.command, "/uploads/item")
    }
    @MainActor func testOverlappingUploadsEachPasteAndStayBusyUntilTheLastFinishes() async {
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.terminalModes[target.id] = true
        var pastes: [String] = []
        mount(s, target) { pastes.append($0) }
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item")])]))
        runner.duringRun = {
            runner.duringRun = nil
            s.dropFiles(DroppedFiles(urls: [self.urls[1]]), on: target)
            XCTAssertTrue(s.fileTransfers[target.id]?.busy == true)
            XCTAssertTrue(pastes.isEmpty)
        }
        await drop([urls[0]], on: target, s)
        XCTAssertEqual(Set(runner.calls), Set(paths.map { CLIArgs.full(["upload", $0], host: target.host) }))
        XCTAssertEqual(pastes, [DropPaths.typed(["/uploads/item"]), DropPaths.typed(["/uploads/item"])])
        XCTAssertTrue(s.chat.draft.isEmpty)
        XCTAssertFalse(s.fileTransfers[target.id]?.busy == true)
    }
    @MainActor func testMockDropsNeverReadFilesUploadOrPaste() async {
        let (s, runner, target) = store(local: false, mock: true)
        defer { s.shutdown() }
        s.terminalModes[target.id] = true
        var pasted: String?
        mount(s, target) { pasted = $0 }
        await drop(urls, on: target, s, chat: true)
        await drop(urls, on: target, s, chat: false)
        XCTAssertTrue(s.chat.draftAttachments.isEmpty)
        XCTAssertNil(s.chat.attachmentFailure)
        XCTAssertNil(s.fileTransfers[target.id])
        XCTAssertNil(pasted)
        XCTAssertTrue(runner.calls.isEmpty)
    }
    @MainActor func testTerminalDropStillPastesAfterTheConversationBindingChanges() async {
        for local in [true, false] {
            let (s, runner, target) = store(local: local)
            defer { s.shutdown() }
            s.terminalModes[target.id] = true
            var pastes: [String] = []
            mount(s, target) { pastes.append($0) }
            runner.reply = .success(.object(["paths": .array([.string("/uploads/item")])]))
            let expected = DropPaths.typed([local ? paths[0] : "/uploads/item"])
            let pasteboard = board { $0.writeObjects([self.urls[0]] as [NSURL]) }
            XCTAssertEqual(s.fileDrops.entered(pasteboard), .copy)
            XCTAssertTrue(s.fileDrops.perform(pasteboard))
            await settle(s, target)
            XCTAssertEqual(pastes, [expected])
            for revision in [UInt64(2), 3] {
                s.frames["studio"]?.units?[0] = unit(revision: revision)
                s.openTerminal(target.host, target.target)
                XCTAssertEqual(s.unitForDisplay(target)?.conversation_revision, revision)
                XCTAssertEqual(s.fileDrops.entered(pasteboard), .copy)
                XCTAssertEqual(s.fileDropHover, target.id)
                XCTAssertTrue(s.fileDrops.perform(pasteboard))
                XCTAssertNil(s.fileDropHover)
                await settle(s, target)
            }
            XCTAssertEqual(pastes, [expected, expected, expected])
            XCTAssertNotEqual(s.fileTransfers[target.id]?.copyLabel, "Copy paths")
        }
    }
    @MainActor func testRevisionChangeDuringUploadStillPastesIntoTheSameUnit() async {
        let (s, runner, target) = store(local: false)
        defer { s.shutdown() }
        s.terminalModes[target.id] = true
        var pasted: String?
        mount(s, target) { pasted = $0 }
        runner.reply = .success(.object(["paths": .array([.string("/uploads/item")])]))
        runner.duringRun = {
            s.frames["studio"]?.units?[0] = self.unit(revision: 9)
            s.openTerminal(target.host, target.target)
        }
        await drop([urls[0]], on: target, s)
        XCTAssertEqual(pasted, DropPaths.typed(["/uploads/item"]))
    }
    @MainActor func testModeAtDropTimeChoosesChipOrTerminalPathAndNeverSubmits() async throws {
        let fixture = try files()
        let (s, runner, target) = store(local: true)
        defer { s.shutdown() }
        var pastes: [String] = []
        mount(s, target) { pastes.append($0) }
        XCTAssertFalse(s.showsTerminal(target), "Threads open chat-first")
        s.terminalModes[target.id] = true
        let pasteboard = board { $0.writeObjects([fixture.files[0]] as [NSURL]) }
        XCTAssertTrue(s.fileDrops.perform(pasteboard))
        XCTAssertEqual(pastes, [DropPaths.typed([fixture.files[0].path])])
        XCTAssertTrue(s.chat.draftAttachments.isEmpty)
        s.terminalModes[target.id] = false
        XCTAssertTrue(s.fileDrops.perform(pasteboard))
        await settle(s, target)
        XCTAssertEqual(pastes.count, 1)
        XCTAssertEqual(s.chat.draftAttachments.map(\.path), [fixture.files[0].path])
        XCTAssertTrue(s.chat.inputs.isEmpty)
        XCTAssertTrue(runner.calls.isEmpty, "A drop never sends")
        XCTAssertTrue(pastes.allSatisfy { !$0.contains(where: \.isNewline) })
        s.terminalModes[target.id] = true
        s.dropFiles(DroppedFiles(urls: [URL(fileURLWithPath: "/tmp/line\nbreak")]), on: target)
        XCTAssertEqual(pastes.count, 1)
        XCTAssertTrue(s.fileTransfers[target.id]?.failed == true)
    }
    @MainActor func testForwarderRefusesReadOnlyThreadsAndMissingSelection() {
        let (s, _, target) = store(local: true)
        defer { s.shutdown() }
        let pasteboard = board { $0.writeObjects([self.urls[0]] as [NSURL]) }
        s.terminalModes[target.id] = false
        s.frames["studio"]?.units?[0].activity = "done"
        s.openTerminal(target.host, target.target)
        XCTAssertFalse(s.canCompose(target))
        XCTAssertEqual(s.fileDrops.entered(pasteboard), [])
        XCTAssertNil(s.fileDropHover)
        XCTAssertFalse(s.fileDrops.perform(pasteboard))
        s.closeTerminal()
        XCTAssertEqual(s.fileDrops.entered(pasteboard), [])
        XCTAssertFalse(s.fileDrops.perform(pasteboard))
    }
}
