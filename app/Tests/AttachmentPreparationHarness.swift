import Foundation
import AppKit
import ImageIO
import UniformTypeIdentifiers

@MainActor private final class PreparationCLI: CLIRunner {
    nonisolated let path: String? = nil
    var calls: [[String]] = []
    var pendingUpload: CheckedContinuation<Envelope, Never>?

    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(args)
        if args.first == "send" { return .success(.object(["result": .string("queued"), "message_id": .string("queued-file")])) }
        if args.first == "upload" { return await withCheckedContinuation { pendingUpload = $0 } }
        return .local("unexpected", "Unexpected fixture command")
    }

    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope {
        preconditionFailure("Fixture must not spawn processes")
    }
}

private final class ScreenshotPromise: NSFilePromiseReceiver {
    override var fileTypes: [String] { [UTType.png.identifier] }
    override var fileNames: [String] { ["Screenshot 1.png"] }

    override func receivePromisedFiles(atDestination directory: URL, options: [AnyHashable: Any],
                                       operationQueue: OperationQueue, reader: @escaping (URL, Error?) -> Void) {
        let file = directory.appendingPathComponent(fileNames[0])
        do {
            try Data("promised".utf8).write(to: file)
            reader(file, nil)
        } catch { reader(file, error) }
    }
}

@main struct AttachmentPreparationHarness {
    @MainActor static func main() async throws {
        let root = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory())
            .appendingPathComponent("prep-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let name = "airship-preparation-" + UUID().uuidString
        let preferences = UserDefaults(suiteName: name)!
        defer { preferences.removePersistentDomain(forName: name) }
        let runner = PreparationCLI()
        let queue = DispatchQueue(label: "synthetic.slow-storage")
        let store = AirshipStore(env: [:], runner: runner, preferences: preferences, feedsEnabled: false)
        let directory = root.appendingPathComponent("images")
        store.chat = ChatSession(draftPreferences: preferences, attachmentDirectory: directory, attachmentWorker: AttachmentWorker(queue: queue))
        defer { store.shutdown() }
        let chat = store.chat
        let target = TermTarget(host: "box-a", target: "worker", title: "worker")
        let other = TermTarget(host: "box-a", target: "other", title: "other")
        var unit = Unit(name: target.target, role: "agent", activity: "idle")
        unit.unit_id = "file-worker"; unit.launch_id = "launch"; unit.conversation_revision = 1
        unit.attachment_support = AttachmentSupport(files: true, images: false)
        store.frames[target.host] = HostStatus(id: target.host, units: [unit, Unit(name: other.target, role: "agent", activity: "idle")])
        store.inventory = [InventoryHost(id: target.host, local: true)]
        store.openTerminal(target.host, target.target)

        let files = (1...11).map { root.appendingPathComponent("notes-\($0).txt") }
        for file in files { try Data("synthetic".utf8).write(to: file) }
        let folder = root.appendingPathComponent("source folder")
        let invalid = root.appendingPathComponent("line\nbreak")
        for path in [folder, invalid] { try FileManager.default.createDirectory(at: path, withIntermediateDirectories: true) }

        try await checkDrops(store, target: target, root: root, directory: directory)
        let pasted = tiff()
        queue.suspend()
        chat.draft = "Initial text"
        store.dropFiles(DroppedFiles(urls: [folder, invalid, files[0]], images: [pasted]), on: target)
        try FileManager.default.removeItem(at: files[0])
        precondition(chat.preparingAttachments && chat.draftAttachments.isEmpty && !chat.canSubmit(target, store: store))
        chat.draft = "Edits during preparation"
        chat.send(target, store: store)
        store.openTerminal(other.host, other.target)
        chat.draft = "Other draft"
        let scope = chat.key(target)
        precondition(chat.isPreparingAttachments(in: scope) && !chat.preparingAttachments && runner.calls.isEmpty)
        queue.resume()
        try await until { !chat.isPreparingAttachments(in: scope) }
        precondition(chat.draft == "Other draft" && chat.draftAttachments.isEmpty)
        store.openTerminal(target.host, target.target)
        precondition(chat.draft == "Edits during preparation " + DropPaths.typed([folder.path]))
        precondition(chat.attachmentFailure?.error?.message?.contains(String(reflecting: invalid.lastPathComponent)) == true)
        precondition(chat.draftAttachments.count == 2)
        let copy = directory.appendingPathComponent(files[0].lastPathComponent)
        let captured = try Data(contentsOf: copy)
        precondition(chat.draftAttachments.first?.path == copy.path && captured == Data("synthetic".utf8))
        let image = chat.draftAttachments[1]
        precondition(image.kind == "image" && image.thumbnail != nil)
        let written = try Data(contentsOf: URL(fileURLWithPath: image.path))
        precondition(written.starts(with: [137, 80, 78, 71]), "A pasted TIFF is stored as PNG")
        precondition(!chat.canSubmit(target, store: store), "Files-only capability blocks the mixed draft")
        chat.send(target, store: store)
        precondition(runner.calls.isEmpty)

        unit.attachment_support = nil
        store.frames[target.host]?.units?[0] = unit
        precondition(chat.canSubmit(target, store: store), "Unknown support allows the mixed draft")
        unit.attachment_support = AttachmentSupport(files: true, images: false)
        store.frames[target.host]?.units?[0] = unit
        chat.draftAttachments.removeAll { $0.id == image.id }
        precondition(!FileManager.default.fileExists(atPath: image.path))
        precondition(chat.canSubmit(target, store: store), "Removing the named image admits Send")
        let started = ContinuousClock.now
        _ = await chat.attachFiles(Array(files[1..<10]), target: target, store: store)?.value
        let batchTime = started.duration(to: .now)
        precondition(chat.draftAttachments.count == 10 && chat.attachmentFailure == nil)
        _ = await chat.attachFiles([files[9]], target: target, store: store)?.value
        precondition(chat.draftAttachments.count == 10 && chat.attachmentFailure == nil, "A full draft ignores an already attached path")
        _ = await chat.attachFiles([files[10]], target: target, store: store)?.value
        precondition(chat.draftAttachments.count == 10 && chat.attachmentFailure?.error?.message == "Attachment limit reached")
        precondition(runner.calls.isEmpty, "Preparation and selection never send or upload")

        store.inventory = [InventoryHost(id: target.host, local: false)]
        let failedText = "  Exact original draft\n"
        chat.draft = failedText
        chat.draftAttachments = [chat.draftAttachments[0]]
        let attachments = chat.draftAttachments
        chat.send(target, store: store)
        try await until { runner.pendingUpload != nil }
        chat.draft = "New draft while uploading"
        runner.pendingUpload?.resume(returning: .local("unreachable", "Synthetic upload failure"))
        runner.pendingUpload = nil
        try await until { !chat.isSending(target) }
        precondition(chat.draft == "New draft while uploading" && chat.draftAttachments.isEmpty)
        chat.close()
        let reopened = ChatSession(draftPreferences: preferences, attachmentDirectory: directory)
        store.chat = reopened
        store.openTerminal(target.host, target.target)
        let failed = reopened.inputs.last!
        precondition(reopened.draft == "New draft while uploading" && reopened.draftAttachments.isEmpty)
        precondition(failed.canRecoverDraft && failed.text == failedText && failed.attachments == attachments)
        precondition(!reopened.restoreInput(failed, target: target, store: store), "Restore protects newer edits")
        reopened.draft = ""
        store.openTerminal(other.host, other.target)
        precondition(!reopened.restoreInput(failed, target: target, store: store), "Restore stays with its original thread")
        store.openTerminal(target.host, target.target)
        precondition(reopened.restoreInput(failed, target: target, store: store))
        precondition(reopened.draft == failedText && reopened.draftAttachments == attachments)
        precondition(runner.calls == [["upload", copy.path]], "Recovery never replays the upload or sends")
        precondition(FileManager.default.fileExists(atPath: copy.path))
        store.inventory = [InventoryHost(id: target.host, local: true)]
        reopened.send(target, store: store)
        try await until { !reopened.isSending(target) }
        precondition(runner.calls.last?.contains(copy.path) == true && reopened.inputs.last?.phase == .queued)
        precondition(!FileManager.default.fileExists(atPath: copy.path))

        var pastes: [String] = []
        store.terminalModes[target.id] = true
        let surface = TerminalDropSurface(attachment: store.terminalAttachment(target)) { text in
            pastes.append(text)
            return true
        }
        store.fileDrops.surface = { _ in surface }
        store.dropFiles(DroppedFiles(promises: [ScreenshotPromise()]), on: target)
        try await until { store.fileTransfers[target.id]?.busy == false }
        let promised = directory.appendingPathComponent("Screenshot 1.png")
        let received = try Data(contentsOf: promised)
        precondition(received == Data("promised".utf8) && pastes == [DropPaths.typed([promised.path])])
        store.closeTerminal()

        let pending = ThreadDraft(LaunchTarget(host: target.host))
        store.pendingSession = pending
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        board.writeObjects([files[1] as NSURL])
        precondition(store.fileDrops.perform(board))
        try FileManager.default.removeItem(at: files[1])
        try await until { !pending.preparingAttachments }
        let staged = directory.appendingPathComponent(files[1].lastPathComponent)
        precondition(pending.attachments.map(\.path) == [staged.path] && FileManager.default.fileExists(atPath: staged.path))
        store.removeAttachment(staged, from: pending)
        precondition(!FileManager.default.fileExists(atPath: staged.path) && pending.attachments.isEmpty && runner.calls.count == 2)
        print("Attachment preparation, mixed folder drop, capability validation and failed-upload recovery passed. Nine-file preparation: \(batchTime).")
    }

    @MainActor private static func checkDrops(_ store: AirshipStore, target: TermTarget, root: URL, directory: URL) async throws {
        let chat = store.chat, manager = FileManager.default
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        for type in NSFilePromiseReceiver.readableDraggedTypes {
            board.declareTypes([NSPasteboard.PasteboardType(type)], owner: nil)
            precondition(FileDropDecoder.accepts(board))
        }

        let durable = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
        let source = URL(fileURLWithPath: ProcessInfo.processInfo.environment["AIRSHIP_CHECK_BUILD"] ?? durable.path)
            .appendingPathComponent(UUID().uuidString + ".txt")
        try Data("persistent".utf8).write(to: source)
        defer { try? manager.removeItem(at: source) }
        let missing = root.appendingPathComponent("missing screenshot.png")
        store.dropFiles(DroppedFiles(urls: [source, missing]), on: target)
        try await until { !chat.preparingAttachments }
        precondition(chat.draftAttachments.map(\.path) == [source.path])
        precondition(chat.attachmentFailure?.error?.message?.contains(missing.lastPathComponent) == true)
        precondition(chat.attachmentFailure?.error?.hint?.isEmpty == false)
        chat.draftAttachments = []
        precondition(manager.fileExists(atPath: source.path))

        let screenshot = root.appendingPathComponent("Screenshot 1.png")
        try Data("first".utf8).write(to: screenshot)
        store.dropFiles(DroppedFiles(urls: [screenshot]), on: target)
        try await until { !chat.preparingAttachments }
        store.dropFiles(DroppedFiles(promises: [ScreenshotPromise()]), on: target)
        try await until { !chat.preparingAttachments }
        let copies = chat.draftAttachments.map { URL(fileURLWithPath: $0.path) }
        let contents = try copies.map { try Data(contentsOf: $0) }
        precondition(contents == [Data("first".utf8), Data("promised".utf8)])
        precondition(copies[0].lastPathComponent == screenshot.lastPathComponent && copies[1].pathExtension == "png")
        precondition(copies.allSatisfy { $0.deletingLastPathComponent().path == directory.path })
        chat.draftAttachments = []
        precondition(copies.allSatisfy { !manager.fileExists(atPath: $0.path) } && manager.fileExists(atPath: screenshot.path))

        let huge = root.appendingPathComponent("large.png")
        try Data().write(to: huge)
        let handle = try FileHandle(forWritingTo: huge)
        try handle.truncate(atOffset: 20 * 1024 * 1024 + 1)
        try handle.close()
        for (count, size, rejected) in [(0, 0, huge), (10, 1, screenshot), (5, 10 * 1024 * 1024, screenshot)] {
            chat.draftAttachments = (0..<count).map { DraftAttachment(path: "/synthetic/\($0)", name: "notes", size: size, kind: "file") }
            chat.attachmentFailure = nil
            store.dropFiles(DroppedFiles(urls: [rejected]), on: target)
            try await until { !chat.preparingAttachments }
            let saved = try manager.contentsOfDirectory(atPath: directory.path)
            precondition(chat.draftAttachments.count == count && chat.attachmentFailure != nil && saved.isEmpty)
        }
        chat.draftAttachments = []
    }

    private static func tiff() -> Data {
        let context = CGContext(data: nil, width: 2, height: 2, bitsPerComponent: 8, bytesPerRow: 0,
                                space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
        let image = context.makeImage()!
        let bytes = NSMutableData()
        let destination = CGImageDestinationCreateWithData(bytes, UTType.tiff.identifier as CFString, 1, nil)!
        CGImageDestinationAddImage(destination, image, nil)
        precondition(CGImageDestinationFinalize(destination))
        return bytes as Data
    }

    @MainActor private static func until(_ ready: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(3)
        while !ready() && ContinuousClock.now < deadline { await Task.yield() }
        precondition(ready(), "Fixture did not reach its checkpoint")
    }
}
