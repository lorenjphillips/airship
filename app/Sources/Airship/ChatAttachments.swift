import SwiftUI
import AppKit
import CryptoKit
import Darwin

extension ChatSession {
    var preparingAttachments: Bool { draftKey.map { isPreparingAttachments(in: $0) } == true }
    func isPreparingAttachments(in scope: String) -> Bool { attachmentJobs.contains(.draft(scope)) }

    func applyAttachments(_ prepared: PreparedAttachments, target: TermTarget, scope: String) {
        guard !prepared.files.isEmpty || !prepared.folders.isEmpty || prepared.failure != nil else { return }
        let failure = prepared.failure?.envelope
        let command = failure == nil ? [] : ["help", "send"]
        func addingFolders(to text: String) -> String {
            guard !prepared.folders.isEmpty else { return text }
            let separator = text.isEmpty || text.last?.isWhitespace == true ? "" : " "
            return text + separator + DropPaths.typed(prepared.folders)
        }

        if draftTarget == target.id && draftKey == scope {
            if !prepared.folders.isEmpty { draft = addingFolders(to: draft) }
            draftAttachments += prepared.files
            attachmentCommand = command; attachmentFailure = failure
        } else {
            var saved = drafts.get(scope)
            saved.title = saved.title ?? target.title
            saved.text = addingFolders(to: saved.text)
            saved.attachments = (saved.attachments ?? []) + prepared.files
            saved.attachmentCommand = command; saved.attachmentFailure = failure
            drafts.put(saved, key: scope)
        }
    }

    func attachmentScope(_ target: TermTarget, store: AirshipStore) -> String {
        if store.terminal?.id == target.id { selectDraft(target, store: store) }
        return key(target)
    }
    func attachments(for target: TermTarget, scope: String? = nil) -> [DraftAttachment] {
        let scope = scope ?? key(target)
        return draftTarget == target.id && draftKey == scope ? draftAttachments : drafts.get(scope).attachments ?? []
    }
    func keepAttachment(_ item: DraftAttachment, target: TermTarget, scope: String? = nil) {
        let scope = scope ?? key(target)
        if draftTarget == target.id && draftKey == scope { draftAttachments.append(item) }
        else {
            var saved = drafts.get(scope); saved.attachments = (saved.attachments ?? []) + [item]
            drafts.put(saved, key: scope)
        }
    }
    func attachmentFailed(_ failure: Envelope, command: [String], target: TermTarget, scope: String? = nil) {
        let scope = scope ?? key(target)
        if draftTarget == target.id && draftKey == scope { attachmentCommand = command; attachmentFailure = failure }
        else {
            var saved = drafts.get(scope); saved.attachmentCommand = command; saved.attachmentFailure = failure
            drafts.put(saved, key: scope)
        }
    }
    func canRestoreInput(_ input: ConversationInput, target: TermTarget, store: AirshipStore) -> Bool {
        store.terminal?.id == target.id && (input.draftKey == nil || input.draftKey == draftKey)
            && input.binding.sameConversation(as: draftBinding)
            && input.canRecoverDraft && canRecoverDraft(store: store)
    }

    @discardableResult func restoreInput(_ input: ConversationInput, target: TermTarget, store: AirshipStore) -> Bool {
        guard canRestoreInput(input, target: target, store: store), inputs.contains(input) else { return false }
        draft = input.text; draftAttachments = input.attachments
        drafts.flush()
        return true
    }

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
    @discardableResult func attachFiles(_ urls: [URL], target: TermTarget, store: AirshipStore, scope: String? = nil, access: DropAccess = .reference) -> Task<Int, Never>? {
        prepareAttachments(DroppedFiles(urls: urls), target: target, store: store, scope: scope, access: access)
    }

    @discardableResult func prepareAttachments(_ files: DroppedFiles, target: TermTarget, store: AirshipStore, scope: String? = nil,
                                               localFolders: Bool = false, providers: [NSItemProvider] = [], access: DropAccess = .reference) -> Task<Int, Never>? {
        guard !store.mock else { return nil }
        let scope = scope ?? attachmentScope(target, store: store)
        let existing = attachments(for: target, scope: scope)
        var seen = Set(existing.map(\.path))
        let files = DroppedFiles(urls: files.urls.filter { $0.isFileURL && seen.insert($0.path).inserted }, images: files.images, promises: files.promises)
        guard !files.isEmpty || !providers.isEmpty else { return nil }
        if let issue = files.limitIssue(providers: providers.count) {
            attachmentFailed(issue.envelope, command: ["help", "send"], target: target, scope: scope)
            return nil
        }
        let job = AttachmentJob.draft(scope)
        guard attachmentJobs.start(job) else {
            let issue = AttachmentIssue.busy
            store.setToast(Toast(message: issue.message, hint: issue.hint, error: true))
            return nil
        }
        let capture = DropCapture(files, providers: providers, in: attachmentFolder, attached: existing.map(\.path), access: access)
        return Task {
            defer { attachmentJobs.end(job) }
            let prepared = await prepare(capture, localFolders: localFolders) { attachments(for: target, scope: scope) } describe: { $0 }
            applyAttachments(prepared, target: target, scope: scope)
            return prepared.files.count
        }
    }

    func prepare<Item: Equatable & Sendable>(_ capture: DropCapture, localFolders: Bool, attached: () -> [Item]?,
                                             describe: @escaping @Sendable ([Item]) -> [DraftAttachment]) async -> PreparedAttachments {
        let directory = attachmentFolder.copies, dropped = capture.attached
        var prepared = PreparedAttachments(overflow: await capture.resolve()), current = attached() ?? []
        while true {
            let prior = prepared, existing = current
            prepared = await attachmentWorker.perform {
                AttachmentWorker.resume(prior, attached: dropped, existing: describe(existing), localFolders: localFolders, directory: directory)
            }
            guard !prepared.overflow.isEmpty, let next = attached(), next != current else { return prepared }
            current = next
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

private enum RemoteChatAttachments {
    static func describe(_ files: [DraftAttachment]) throws -> [[String: JSONValue]] {
        guard files.count <= AttachmentWorker.maxFiles else { throw limit() }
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
            guard before.st_size <= AttachmentWorker.maxFileBytes else { throw limit() }
            var hash = SHA256(), size = 0
            while let data = try handle.read(upToCount: 64 * 1024), !data.isEmpty {
                size += data.count; total += data.count
                guard size <= AttachmentWorker.maxFileBytes, total <= AttachmentWorker.maxDraftBytes else { throw limit() }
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
