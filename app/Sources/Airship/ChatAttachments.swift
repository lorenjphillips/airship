import SwiftUI
import AppKit
import CryptoKit
import Darwin

extension ChatSession {
    func submitAttachments(_ input: ConversationInput, target: TermTarget, store: AirshipStore) async -> (Envelope, [String]) {
        guard !store.mock, !input.attachments.isEmpty, store.inventory.first(where: { $0.id == target.host })?.isLocal != true else {
            return (await store.cli.run(input.command, host: target.host, timeout: input.attachments.isEmpty ? 30 : 660), input.command)
        }
        let upload = ["upload"] + input.attachments.map(\.path)
        do {
            var descriptors = try await Task.detached(priority: .userInitiated) { try RemoteChatAttachments.describe(input.attachments) }.value
            let reply = await store.cli.run(upload, host: target.host, timeout: 660)
            guard reply.succeeded else {
                let inspection = reply.error?.details?["operation_id"]?.string.map { ["operation", "show", $0] }
                return (.local("attachment_upload_failed", reply.error?.message ?? "Attachment upload failed",
                               hint: [reply.error?.hint, "No message was sent. Retry Send to upload again."].compactMap { $0 }.joined(separator: " ")), inspection ?? upload)
            }
            guard reply.data?["host"]?.string == target.host,
                  let directory = reply.data?["dir"]?.string, directory.hasPrefix("/"), directory != "/",
                  let paths = reply.data?["paths"]?.array, paths.count == descriptors.count,
                  paths.allSatisfy({ $0.string?.hasPrefix(directory + "/") == true && $0.string?.contains("/../") == false }) else {
                return (.local("attachment_upload_failed", "Upload returned incomplete destination ownership", hint: "No message was sent. Reconnect the destination and retry Send."), upload)
            }
            var arguments: [String] = []
            for index in descriptors.indices {
                descriptors[index]["host"] = .string(target.host)
                descriptors[index]["host_path"] = paths[index]
                let data = try JSONEncoder().encode(JSONValue.object(descriptors[index]))
                arguments += ["--attachment", String(decoding: data, as: UTF8.self)]
            }
            let original = input.attachments.flatMap(\.arguments)
            let end = input.command.count - 1, start = end - original.count
            guard start >= 4, Array(input.command[start..<end]) == original else {
                return (.local("attachment_upload_failed", "Attachment command no longer matches its draft", hint: "No message was sent. Reattach the files and retry Send."), upload)
            }
            var command = input.command
            command.replaceSubrange(start..<end, with: arguments)
            return (await store.cli.run(command, host: target.host, timeout: 660), command)
        } catch {
            let issue = error as? AttachmentIssue
            return (.local("attachment_upload_failed", issue?.message ?? "Could not read attachment", hint: issue?.hint ?? "No message was sent. Check the original files and retry Send."), upload)
        }
    }
    func attachFiles(_ urls: [URL], target: TermTarget, store: AirshipStore, scope: String? = nil) {
        guard !store.mock else { return }
        let scope = scope ?? attachmentScope(target, store: store)
        for url in urls where url.isFileURL {
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            do {
                let info = try url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
                guard info.isRegularFile == true else { throw AttachmentIssue(message: "Choose individual files", hint: "Folders are never uploaded as chat attachments.") }
                let size = info.fileSize ?? 0
                guard size <= 20 * 1024 * 1024, attachments(for: target, scope: scope).count < 10,
                      attachments(for: target, scope: scope).reduce(size, { $0 + $1.size }) <= 50 * 1024 * 1024 else {
                    throw AttachmentIssue(message: "Attachment limit reached", hint: "Use up to 10 files, 20 MiB each and 50 MiB total.")
                }
                guard !attachments(for: target, scope: scope).contains(where: { $0.path == url.path }) else { continue }
                let image = ["png", "jpg", "jpeg", "gif", "webp"].contains(url.pathExtension.lowercased())
                var thumbnail: Data?
                if image, let source = NSImage(contentsOf: url) {
                    let thumb = NSImage(size: NSSize(width: 40, height: 40))
                    thumb.lockFocus(); source.draw(in: NSRect(x: 0, y: 0, width: 40, height: 40)); thumb.unlockFocus()
                    thumbnail = thumb.tiffRepresentation
                }
                keepAttachment(DraftAttachment(path: url.path, name: url.lastPathComponent, size: size, kind: image ? "image" : "file", thumbnail: thumbnail), target: target, scope: scope)
            } catch {
                let issue = error as? AttachmentIssue
                attachmentFailed(.local("attachment_type_unsupported", issue?.message ?? "Could not read attachment", hint: issue?.hint ?? "Choose the file again and check its permissions."),
                                 command: ["help", "send"], target: target, scope: scope)
            }
        }
    }
    func saveImage(_ data: Data) -> URL? {
        guard data.count <= 20 * 1024 * 1024 else { return nil }
        let url = attachmentDirectory.appendingPathComponent("Pasted image \(UUID().uuidString).png")
        do {
            try FileManager.default.createDirectory(at: attachmentDirectory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            try data.write(to: url, options: .atomic)
            return url
        } catch { return nil }
    }
    func attachImage(_ data: Data, target: TermTarget, store: AirshipStore, scope: String? = nil) {
        guard !store.mock else { return }
        let scope = scope ?? attachmentScope(target, store: store)
        if let url = saveImage(data) { attachFiles([url], target: target, store: store, scope: scope) }
        else {
            attachmentFailed(.local("attachment_upload_failed", "Could not save pasted image", hint: "Images are limited to 20 MiB. Save the image as a file and attach it again."), command: ["help", "send"], target: target, scope: scope)
        }
    }
    func chooseAttachments(target: TermTarget, store: AirshipStore) {
        guard !store.mock, let window = NSApp.keyWindow else { return }
        let scope = attachmentScope(target, store: store)
        let panel = NSOpenPanel()
        panel.canChooseFiles = true; panel.canChooseDirectories = false; panel.allowsMultipleSelection = true
        panel.prompt = "Attach"; panel.message = "Choose files or images (20 MiB each)."
        panel.beginSheetModal(for: window) { response in
            guard response == .OK else { return }
            Task { @MainActor in self.attachFiles(panel.urls, target: target, store: store, scope: scope) }
        }
    }
}
private struct AttachmentIssue: Error { let message: String; let hint: String }

private enum RemoteChatAttachments {
    static func describe(_ files: [DraftAttachment]) throws -> [[String: JSONValue]] {
        guard files.count <= 10 else { throw limit() }
        var total = 0
        return try files.map { file in
            let url = URL(fileURLWithPath: file.path).resolvingSymlinksInPath()
            let descriptor = Darwin.open(url.path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK)
            guard descriptor >= 0 else { throw AttachmentIssue(message: "Could not read \(file.name)", hint: "No message was sent. Check the original file and retry Send.") }
            let handle = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
            defer { try? handle.close() }
            var before = stat(), after = stat()
            guard fstat(descriptor, &before) == 0, before.st_mode & S_IFMT == S_IFREG else {
                throw AttachmentIssue(message: "Choose individual files", hint: "No message was sent. Folders and special files cannot be chat attachments.")
            }
            guard before.st_size <= 20 * 1024 * 1024 else { throw limit() }
            var hash = SHA256(), size = 0
            while let data = try handle.read(upToCount: 64 * 1024), !data.isEmpty {
                size += data.count; total += data.count
                guard size <= 20 * 1024 * 1024, total <= 50 * 1024 * 1024 else { throw limit() }
                hash.update(data: data)
            }
            guard fstat(descriptor, &after) == 0, before.st_dev == after.st_dev, before.st_ino == after.st_ino,
                  before.st_size == after.st_size, size == before.st_size,
                  before.st_mtimespec.tv_sec == after.st_mtimespec.tv_sec, before.st_mtimespec.tv_nsec == after.st_mtimespec.tv_nsec,
                  before.st_ctimespec.tv_sec == after.st_ctimespec.tv_sec, before.st_ctimespec.tv_nsec == after.st_ctimespec.tv_nsec else {
                throw AttachmentIssue(message: "Attachment changed while reading", hint: "No message was sent. Finish editing the file and retry Send.")
            }
            var value: [String: JSONValue] = ["name": .string(file.name), "size": .number(Double(size)), "kind": .string(file.kind),
                                            "delivery": .string("host_reference"), "sha256": .string(hash.finalize().map { String(format: "%02x", $0) }.joined())]
            if let start = file.lineStart {
                value["line_start"] = .number(Double(start)); value["line_end"] = .number(Double(file.lineEnd ?? start))
            }
            return value
        }
    }
    private static func limit() -> AttachmentIssue {
        AttachmentIssue(message: "Attachment limit reached", hint: "No message was sent. Use up to 10 files, 20 MiB each and 50 MiB total.")
    }
}
