import SwiftUI
import AppKit

struct DroppedFiles: Equatable {
    var urls: [URL] = []
    var images: [Data] = []
    var promises: [NSFilePromiseReceiver] = []
    var isEmpty: Bool { urls.isEmpty && images.isEmpty && promises.isEmpty }
    func limitIssue(providers: Int) -> AttachmentIssue? {
        guard urls.count + images.count + promises.count + providers <= AttachmentWorker.maxItems else { return .selectionLimit }
        var remaining = AttachmentWorker.maxFileBytes
        for image in images {
            guard image.count <= remaining else { return .selectionLimit }
            remaining -= image.count
        }
        return nil
    }
}

enum FileDropDecoder {
    static let selectionType = NSPasteboard.PasteboardType("party.airship.file-selection")
    static let promiseTypes = NSFilePromiseReceiver.readableDraggedTypes.map { NSPasteboard.PasteboardType($0) }
    static let fileTypes = [selectionType, .fileURL] + promiseTypes
    static let types = fileTypes + [.png, .tiff]
    static let contentTypes = types.map(\.rawValue)

    static func accepts(_ pasteboard: NSPasteboard) -> Bool { pasteboard.availableType(from: types) != nil }

    static func read(_ pasteboard: NSPasteboard) -> DroppedFiles {
        var urls: [URL] = []
        if let data = pasteboard.data(forType: selectionType), let paths = try? JSONDecoder().decode([String].self, from: data) {
            urls = paths.filter { $0.hasPrefix("/") }.map { URL(fileURLWithPath: $0, isDirectory: false) }
        }
        if urls.isEmpty, pasteboard.availableType(from: promiseTypes) != nil,
           let promises = pasteboard.readObjects(forClasses: [NSFilePromiseReceiver.self]) as? [NSFilePromiseReceiver], !promises.isEmpty {
            return DroppedFiles(promises: promises)
        }
        if urls.isEmpty {
            urls = (pasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? []).filter(\.isFileURL)
        }
        var seen = Set<String>()
        urls = urls.filter { seen.insert($0.path).inserted }
        guard urls.isEmpty else { return DroppedFiles(urls: urls) }
        if let png = pasteboard.data(forType: .png) { return DroppedFiles(images: [png]) }
        if let tiff = pasteboard.data(forType: .tiff) { return DroppedFiles(images: [tiff]) }
        return DroppedFiles()
    }

    static func provider(path: String, selection: Set<String>) -> NSItemProvider {
        let provider = NSItemProvider(object: URL(fileURLWithPath: path, isDirectory: false) as NSURL)
        let paths = selection.contains(path) ? selection.sorted() : [path]
        provider.registerDataRepresentation(forTypeIdentifier: selectionType.rawValue, visibility: .ownProcess) { completion in
            completion(try? JSONEncoder().encode(paths), nil); return nil
        }
        return provider
    }
}

enum FileDropNotice {
    static let mountAttempts = 60
    static func items(_ count: Int) -> String { "\(count) item\(count == 1 ? "" : "s")" }
    static func untyped(_ count: Int) -> String { "Could not type " + items(count) + " into Terminal" }
    static func missed(_ count: Int, on title: String?) -> String { items(count) + " not added" + (title.map { " to " + $0 } ?? "") + ": the thread changed during the drop" }
}

struct FileTransfer: Equatable {
    var message: String
    var busy = false
    var hint: String?
    var command: String?
    var failed = false
    var copyLabel = "Copy command"

    static func unpasted(_ paths: [String], reason: String) -> FileTransfer {
        FileTransfer(message: FileDropNotice.untyped(paths.count), hint: reason + " Copy the paths to use them.",
                     command: Shell.join(paths), failed: true, copyLabel: "Copy paths")
    }
}

struct TerminalDropSurface {
    let attachment: TerminalAttachment
    var id = UUID()
    var ended = false
    var ready = true
    let paste: @MainActor (String) -> Bool
}

@MainActor private final class FileDropDestination {
    let attachment: TerminalAttachment
    private let selection: Int
    private let generation: Int
    private var surfaceID: UUID?

    init(_ target: TermTarget, store: AirshipStore) {
        attachment = store.terminalAttachment(target)
        selection = store.fileDropGeneration
        generation = store.termGeneration
        surfaceID = store.showsTerminal(target) ? store.fileDrops.surface(target.id)?.id : nil
    }

    func matches(_ store: AirshipStore, surface: TerminalDropSurface?) -> Bool {
        let target = attachment.target
        return selection == store.fileDropGeneration && generation == store.termGeneration
            && (surfaceID == nil || surfaceID == surface?.id)
            && store.acceptsFileDrop(target) && store.terminalAttachment(target) == attachment
            && TerminalAttachment(target: target, unit: store.unit(target.host, target.target)) == attachment
    }

    func pasteIfReady(_ paths: [String], in store: AirshipStore) -> FileTransfer? {
        let target = attachment.target
        let surface = store.fileDrops.surface(target.id)
        guard matches(store, surface: surface), store.showsTerminal(target), store.sessionSurfaceVisible, !store.termEnded else {
            return .unpasted(paths, reason: "The terminal changed or closed.")
        }
        guard let surface else { return nil }
        guard surface.attachment == attachment, !surface.ended else {
            return .unpasted(paths, reason: "The terminal changed or closed.")
        }
        surfaceID = surface.id
        guard surface.ready else { return nil }
        guard surface.paste(DropPaths.typed(paths)) else { return .unpasted(paths, reason: "Terminal rejected the paste.") }
        return FileTransfer(message: FileDropNotice.items(paths.count) + " added to Terminal")
    }
}

@MainActor final class FileDropForwarder {
    private weak var store: AirshipStore?
    var surface: @MainActor (String) -> TerminalDropSurface?
    var waitForMount: @MainActor () async throws -> Void = { try await Task.sleep(for: .milliseconds(250)) }

    init(store: AirshipStore) {
        self.store = store
        surface = { [weak store] in store?.terminals.peek($0)?.dropSurface }
    }

    func entered(_ pasteboard: NSPasteboard) -> NSDragOperation {
        if let draft = store?.pendingSession, draft.editable, pasteboard.availableType(from: FileDropDecoder.fileTypes) != nil { return .copy }
        guard let store, let target = store.terminal, FileDropDecoder.accepts(pasteboard), store.acceptsFileDrop(target) else { return [] }
        store.hoverFileDrop(target.id)
        return .copy
    }

    func exited() { store?.hoverFileDrop(nil) }

    func perform(_ pasteboard: NSPasteboard) -> Bool {
        guard let store else { return false }
        store.hoverFileDrop(nil)
        if let draft = store.pendingSession, draft.editable { return stage(pasteboard, in: draft) }
        guard let target = store.terminal, store.acceptsFileDrop(target) else { return false }
        let files = FileDropDecoder.read(pasteboard)
        guard !files.isEmpty else { return false }
        store.dropFiles(files, on: target)
        return true
    }

    func perform(_ providers: [NSItemProvider]) {
        guard let store else { return }
        if let draft = store.pendingSession, draft.editable {
            store.dropFiles(DroppedFiles(), on: draft, providers: providers)
        } else if let target = store.terminal {
            store.dropFiles(DroppedFiles(), on: target, providers: providers)
        }
    }

    private func stage(_ pasteboard: NSPasteboard, in draft: ThreadDraft) -> Bool {
        let files = FileDropDecoder.read(pasteboard)
        guard !files.isEmpty else { return false }
        store?.dropFiles(files, on: draft)
        return true
    }

    func attach(_ pasteboard: NSPasteboard) -> Bool {
        if let draft = store?.pendingSession, draft.editable {
            return pasteboard.availableType(from: FileDropDecoder.fileTypes) != nil && stage(pasteboard, in: draft)
        }
        guard let store, let target = store.terminal, !store.showsTerminal(target), store.canCompose(target),
              pasteboard.availableType(from: FileDropDecoder.fileTypes) != nil || pasteboard.availableType(from: [.string]) == nil else { return false }
        let files = FileDropDecoder.read(pasteboard)
        guard !files.isEmpty else { return false }
        store.dropFiles(files, on: target)
        return true
    }
}

extension AirshipStore {
    func acceptsFileDrop(_ target: TermTarget) -> Bool {
        guard active, terminal?.id == target.id else { return false }
        if showsTerminal(target) { return true }
        return historyHit == nil && canCompose(target)
    }

    func hoverFileDrop(_ id: String?) {
        if fileDropHover != id { fileDropHover = id }
    }

    fileprivate func reportMissedDrop(_ count: Int, on target: TermTarget?) {
        setToast(Toast(message: FileDropNotice.missed(count, on: target?.title), hint: "Drop the files on the thread again.", error: true))
    }

    func deliver(_ urls: [URL], draft: ThreadDraft?, target: TermTarget?) {
        if let draft, draft.editable, pendingSession === draft { draft.attach(urls); return }
        guard let destination = draft?.opened ?? target, acceptsFileDrop(destination) else {
            reportMissedDrop(urls.count, on: draft?.opened ?? target)
            return
        }
        dropFiles(DroppedFiles(urls: urls), on: destination)
    }

    func dropFiles(_ files: DroppedFiles, on draft: ThreadDraft, providers: [NSItemProvider] = []) {
        guard !mock, draft.editable, pendingSession === draft else { return }
        let session = chat, job = AttachmentJob.pending(draft.owner)
        if let issue = files.limitIssue(providers: providers.count) {
            draft.attachmentIssue = issue
            return
        }
        guard session.attachmentJobs.start(job) else {
            draft.attachmentIssue = .busy
            return
        }
        let directory = session.attachmentDirectory
        let capture = DropCapture(files, providers: providers, in: directory, remaining: AttachmentWorker.maxFiles - draft.attachments.count)
        draft.preparingAttachments = true
        Task {
            defer { session.attachmentJobs.end(job); draft.preparingAttachments = false }
            var prepared = PreparedAttachments(overflow: await capture.resolve()), existing: [URL]
            repeat {
                let prior = prepared, current = draft.attachments
                existing = current
                prepared = await session.attachmentWorker.perform {
                    let attached = current.map { url in
                        DraftAttachment(path: url.path, name: url.lastPathComponent,
                                        size: (try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0, kind: "file")
                    }
                    return AttachmentWorker.resume(prior, existing: attached, directory: directory)
                }
            } while pendingSession === draft && draft.editable && draft.attachments != existing && !prepared.overflow.isEmpty
            guard pendingSession === draft, draft.editable else {
                session.drafts.removeCopies(prepared.files.map(\.path))
                reportMissedDrop(prepared.files.count, on: nil)
                return
            }
            deliver(prepared.urls, draft: draft, target: nil)
            draft.attachmentIssue = prepared.failure
        }
    }

    @discardableResult func dropFiles(_ files: DroppedFiles, on target: TermTarget, providers: [NSItemProvider] = [], staged: Bool = false) -> Task<Int, Never>? {
        guard acceptsFileDrop(target), !files.isEmpty || !providers.isEmpty else { return nil }
        guard showsTerminal(target) else {
            let local = inventory.first(where: { $0.id == target.host })?.isLocal == true
            let task = chat.prepareAttachments(files, target: target, store: self, localFolders: local, providers: providers, access: staged ? .transfer : .capture)
            NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
            return task
        }
        guard !mock else { return nil }
        let destination = FileDropDestination(target, store: self)
        if staged || files.urls.contains(where: { $0.path.contains(where: \.isNewline) }) {
            dropTerminalFiles(files.urls, on: target, destination: destination)
            return nil
        }
        if let issue = DroppedFiles(images: files.images, promises: files.promises).limitIssue(providers: providers.count) {
            fileTransfers[target.id] = FileTransfer(message: issue.message, hint: issue.hint, failed: true)
            return nil
        }
        let directory = chat.attachmentDirectory, session = chat
        let job = AttachmentJob.terminal(target.id)
        guard session.attachmentJobs.start(job) else {
            setToast(Toast(message: AttachmentIssue.busy.message, hint: AttachmentIssue.busy.hint, error: true))
            return nil
        }
        let capture = DropCapture(files, providers: providers, in: directory, remaining: AttachmentWorker.maxFiles)
        if providers.isEmpty && capture.inPlace {
            session.attachmentJobs.end(job)
            dropTerminalFiles(files.urls, on: target, destination: destination)
            return nil
        }
        fileTransfers[target.id] = FileTransfer(message: "Preparing files…", busy: true)
        Task {
            defer { session.attachmentJobs.end(job); sweepAttachments() }
            let batch = await capture.resolve()
            let prepared = await session.attachmentWorker.perform {
                AttachmentWorker.prepare(batch, existing: [], localFolders: true, directory: directory, terminal: true)
            }
            if let failure = prepared.failure {
                session.drafts.removeCopies(prepared.files.map(\.path))
                fileTransfers[target.id] = FileTransfer(message: failure.message, hint: failure.hint, failed: true)
                return
            }
            let urls = prepared.urls
            guard destination.matches(self, surface: fileDrops.surface(target.id)), showsTerminal(target) else {
                fileTransfers[target.id] = FileTransfer(message: "Files ready for \(target.title)", hint: "The thread changed during preparation. Copy the paths to use them.", command: Shell.join(urls.map(\.path)), copyLabel: "Copy paths")
                return
            }
            dropTerminalFiles(urls, on: target, destination: destination)
        }
        return nil
    }

    private func dropTerminalFiles(_ urls: [URL], on target: TermTarget, destination: FileDropDestination) {
        guard urls.allSatisfy({ !$0.path.contains(where: \.isNewline) }) else {
            fileTransfers[target.id] = FileTransfer(message: "File names with line breaks cannot be typed into Terminal", hint: "Rename the file and drop it again.", failed: true)
            return
        }
        pendingFileDrops[target.id, default: 0] += 1
        guard inventory.first(where: { $0.id == target.host })?.isLocal != true else {
            typeIntoTerminal(urls.map(\.path), destination: destination)
            return
        }
        fileTransfers[target.id] = FileTransfer(message: "Uploading \(FileDropNotice.items(urls.count)) to \(label(target.host))…", busy: true)
        Task {
            let args = ["upload"] + urls.map(\.path)
            let scoped = urls.filter { $0.startAccessingSecurityScopedResource() }
            let reply = await cli.run(args, host: target.host, timeout: 660)
            scoped.forEach { $0.stopAccessingSecurityScopedResource() }
            let command = "airship " + Shell.join(CLIArgs.full(args, host: target.host))
            guard reply.succeeded else {
                finishDrop(FileTransfer(message: reply.error?.message ?? "Upload failed", hint: reply.error?.hint ?? "Check the host connection and drop the files again.", command: command, failed: true), on: target.id)
                return
            }
            let paths = (reply.data?["paths"]?.array ?? []).compactMap(\.string)
            guard paths.count == urls.count, paths.allSatisfy({ !$0.isEmpty && !$0.contains(where: \.isNewline) }) else {
                finishDrop(FileTransfer(message: "Upload returned incomplete paths", hint: "Nothing was typed. Drop the files again.", command: command, failed: true), on: target.id)
                return
            }
            typeIntoTerminal(paths, destination: destination)
        }
    }

    private func typeIntoTerminal(_ paths: [String], destination: FileDropDestination) {
        let id = destination.attachment.key
        if let result = destination.pasteIfReady(paths, in: self) {
            finishDrop(result, on: id)
            return
        }
        if fileTransfers[id]?.busy != true || fileTransfers[id]?.failed != true {
            fileTransfers[id] = FileTransfer(message: "Waiting for Terminal…", busy: true)
        }
        Task {
            for _ in 0..<FileDropNotice.mountAttempts {
                do { try await fileDrops.waitForMount() } catch { break }
                if let result = destination.pasteIfReady(paths, in: self) {
                    finishDrop(result, on: id)
                    return
                }
            }
            finishDrop(.unpasted(paths, reason: "Terminal was not ready."), on: id)
        }
    }

    private func finishDrop(_ result: FileTransfer, on id: String) {
        let remaining = max(0, (pendingFileDrops[id] ?? 1) - 1)
        pendingFileDrops[id] = remaining == 0 ? nil : remaining
        var transfer = result
        if let previous = fileTransfers[id], previous.busy, previous.failed, !result.failed { transfer = previous }
        transfer.busy = remaining > 0
        fileTransfers[id] = transfer
        if !transfer.failed && !transfer.busy { clearFileTransfer(id, after: 4) }
    }

    private func clearFileTransfer(_ id: String, after delay: TimeInterval) {
        guard let shown = fileTransfers[id] else { return }
        Task {
            try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            if fileTransfers[id] == shown, !shown.busy { fileTransfers[id] = nil }
        }
    }
}

struct FileDropTarget: ViewModifier {
    @Environment(AirshipStore.self) private var store
    let target: TermTarget

    func body(content: Content) -> some View {
        content
            .onDrop(of: FileDropDecoder.contentTypes, delegate: Delegate(forwarder: store.fileDrops))
            .overlay {
                if store.fileDropHover == target.id {
                    RoundedRectangle(cornerRadius: 8).strokeBorder(P.accent, lineWidth: 2)
                        .padding(3).overlay(alignment: .top) {
                            Text(store.showsTerminal(target) ? "Type paths into \(target.title)" : "Attach to \(target.title)").textStyle(.captionMedium).foregroundStyle(P.accentText)
                                .padding(8).background(P.accentSoft, in: RoundedRectangle(cornerRadius: 7)).padding(8)
                        }.allowsHitTesting(false)
                }
            }
            .onDisappear { if store.fileDropHover == target.id { store.hoverFileDrop(nil) } }
    }

    private struct Delegate: DropDelegate {
        let forwarder: FileDropForwarder
        private var pasteboard: NSPasteboard { NSPasteboard(name: .drag) }
        func validateDrop(info: DropInfo) -> Bool { forwarder.entered(pasteboard) == .copy }
        func dropEntered(info: DropInfo) { _ = forwarder.entered(pasteboard) }
        func dropUpdated(info: DropInfo) -> DropProposal? { DropProposal(operation: forwarder.entered(pasteboard) == .copy ? .copy : .forbidden) }
        func dropExited(info: DropInfo) { forwarder.exited() }
        func performDrop(info: DropInfo) -> Bool {
            if forwarder.perform(pasteboard) { return true }
            let providers = info.itemProviders(for: FileDropDecoder.contentTypes)
            guard !providers.isEmpty else { return false }
            forwarder.perform(providers)
            return true
        }
    }
}

struct FileTransferFeedback: View {
    @Environment(AirshipStore.self) private var store
    let target: TermTarget
    var body: some View {
        if let transfer = store.fileTransfers[target.id] {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 6) {
                    if transfer.busy { ProgressView().controlSize(.small) }
                    Text(transfer.message).textStyle(.caption).foregroundStyle(transfer.failed ? P.badFg : P.text2).lineLimit(2)
                    Spacer(minLength: 0)
                    if !transfer.busy { AIconButton(.close, size: .sm, help: "Dismiss file status") { store.fileTransfers[target.id] = nil } }
                }
                if let hint = transfer.hint { Text(hint).textStyle(.caption).foregroundStyle(P.text2).lineLimit(2).help(hint) }
                if let command = transfer.command {
                    AButton(transfer.copyLabel, kind: .quiet, size: .sm, help: command) { copyText(command) }
                }
            }.accessibilityElement(children: .contain)
        }
    }
}
