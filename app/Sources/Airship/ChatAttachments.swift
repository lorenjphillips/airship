import SwiftUI
import AppKit

extension ChatSession {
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
    func attachImage(_ data: Data, target: TermTarget, store: AirshipStore, scope: String? = nil) {
        guard !store.mock else { return }
        let scope = scope ?? attachmentScope(target, store: store)
        do {
            let root = attachmentDirectory
            try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            guard data.count <= 20 * 1024 * 1024 else { throw AttachmentIssue(message: "Image exceeds 20 MiB", hint: "Resize the image before pasting it.") }
            let url = root.appendingPathComponent("Pasted image \(UUID().uuidString).png")
            try data.write(to: url, options: .atomic)
            attachFiles([url], target: target, store: store, scope: scope)
        } catch {
            attachmentFailed(.local("attachment_upload_failed", "Could not save pasted image", hint: "Save the image as a file and attach it again."), command: ["help", "send"], target: target, scope: scope)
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
