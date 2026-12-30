import Foundation
import ImageIO
import UniformTypeIdentifiers

@MainActor private final class PreparationCLI: CLIRunner {
    nonisolated let path: String? = nil
    var calls: [[String]] = []
    var pendingUpload: CheckedContinuation<Envelope, Never>?

    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(args)
        if args.first == "upload" { return await withCheckedContinuation { pendingUpload = $0 } }
        return .local("unexpected", "Unexpected fixture command")
    }

    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope {
        preconditionFailure("Fixture must not spawn processes")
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

        let pasted = tiff()
        queue.suspend()
        chat.draft = "Initial text"
        store.dropFiles(DroppedFiles(urls: [folder, invalid, files[0]], images: [pasted]), on: target)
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
        precondition(chat.draftAttachments.count == 2 && chat.draftAttachments.first?.path == files[0].path)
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
        precondition(runner.calls == [["upload", files[0].path]], "Recovery never replays the upload or sends")
        print("Attachment preparation, mixed folder drop, capability validation and failed-upload recovery passed. Nine-file preparation: \(batchTime).")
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
