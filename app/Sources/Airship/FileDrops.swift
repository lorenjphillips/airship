import SwiftUI
import AppKit
import UniformTypeIdentifiers

struct DroppedFiles: Equatable {
    var urls: [URL] = []
    var images: [Data] = []
    var isEmpty: Bool { urls.isEmpty && images.isEmpty }
}

enum FileDropDecoder {
    static let selectionType = NSPasteboard.PasteboardType("party.airship.file-selection")
    static let types: [NSPasteboard.PasteboardType] = [selectionType, .fileURL, .png, .tiff]
    static let contentTypes: [UTType] = [.fileURL, .png, .tiff]

    static func accepts(_ pasteboard: NSPasteboard) -> Bool { pasteboard.availableType(from: types) != nil }

    static func read(_ pasteboard: NSPasteboard) -> DroppedFiles {
        var urls: [URL] = []
        if let data = pasteboard.data(forType: selectionType), let paths = try? JSONDecoder().decode([String].self, from: data) {
            urls = paths.filter { $0.hasPrefix("/") }.map { URL(fileURLWithPath: $0) }
        }
        if urls.isEmpty {
            urls = (pasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? []).filter(\.isFileURL)
        }
        var seen = Set<String>()
        urls = urls.filter { seen.insert($0.path).inserted }
        guard urls.isEmpty else { return DroppedFiles(urls: urls) }
        if let png = pasteboard.data(forType: .png) { return DroppedFiles(images: [png]) }
        if let tiff = pasteboard.data(forType: .tiff), let bitmap = NSBitmapImageRep(data: tiff),
           let png = bitmap.representation(using: .png, properties: [:]) { return DroppedFiles(images: [png]) }
        return DroppedFiles()
    }

    static func provider(path: String, selection: Set<String>) -> NSItemProvider {
        let provider = NSItemProvider(object: URL(fileURLWithPath: path) as NSURL)
        let paths = selection.contains(path) ? selection.sorted() : [path]
        provider.registerDataRepresentation(forTypeIdentifier: selectionType.rawValue, visibility: .ownProcess) { completion in
            completion(try? JSONEncoder().encode(paths), nil); return nil
        }
        return provider
    }
}

struct FileTransfer: Equatable {
    var message: String
    var busy = false
    var hint: String?
    var command: String?
    var failed = false
    var copyLabel = "Copy command"
}

@MainActor final class FileDropForwarder {
    private weak var store: AirshipStore?
    init(store: AirshipStore) { self.store = store }

    func entered(_ pasteboard: NSPasteboard) -> NSDragOperation {
        if let draft = store?.pendingSession, draft.editable, pasteboard.availableType(from: [.fileURL, FileDropDecoder.selectionType]) != nil { return .copy }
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
        Task {
            var urls: [URL] = []
            for provider in providers {
                let url: URL? = await withCheckedContinuation { continuation in
                    _ = provider.loadObject(ofClass: URL.self) { url, _ in continuation.resume(returning: url) }
                }
                if let url, url.isFileURL, !urls.contains(url) { urls.append(url) }
            }
            guard let store, let target = store.terminal, !urls.isEmpty else { return }
            store.dropFiles(DroppedFiles(urls: urls), on: target)
        }
    }

    private func stage(_ pasteboard: NSPasteboard, in draft: ThreadDraft) -> Bool {
        let urls = FileDropDecoder.read(pasteboard).urls
        draft.attach(urls)
        return !urls.isEmpty
    }

    func attach(_ pasteboard: NSPasteboard) -> Bool {
        if let draft = store?.pendingSession, draft.editable {
            return pasteboard.availableType(from: [.fileURL]) != nil && stage(pasteboard, in: draft)
        }
        guard let store, let target = store.terminal, !store.showsTerminal(target), store.canCompose(target),
              pasteboard.availableType(from: [.fileURL]) != nil || pasteboard.availableType(from: [.string]) == nil else { return false }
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

    func dropFiles(_ files: DroppedFiles, on target: TermTarget) {
        guard acceptsFileDrop(target), !files.isEmpty else { return }
        guard showsTerminal(target) else {
            attachToDraft(files, target: target)
            return
        }
        guard !mock else { return }
        var urls = files.urls
        for image in files.images {
            guard let url = chat.saveImage(image) else {
                fileTransfers[target.id] = FileTransfer(message: "Could not save dropped image", hint: "Save the image as a file and drop it again.", failed: true)
                return
            }
            urls.append(url)
        }
        guard urls.allSatisfy({ !$0.path.contains(where: \.isNewline) }) else {
            fileTransfers[target.id] = FileTransfer(message: "File names with line breaks cannot be typed into Terminal", hint: "Rename the file and drop it again.", failed: true)
            return
        }
        guard inventory.first(where: { $0.id == target.host })?.isLocal != true else {
            typeIntoTerminal(urls.map(\.path), target: target)
            return
        }
        let owner = unitForDisplay(target)?.unit_id
        fileUploads[target.id, default: 0] += 1
        fileTransfers[target.id] = FileTransfer(message: "Uploading \(urls.count) item\(urls.count == 1 ? "" : "s") to \(label(target.host))…", busy: true)
        Task {
            let args = ["upload"] + urls.map(\.path)
            let scoped = urls.filter { $0.startAccessingSecurityScopedResource() }
            let reply = await cli.run(args, host: target.host, timeout: 660)
            scoped.forEach { $0.stopAccessingSecurityScopedResource() }
            let remaining = max(0, (fileUploads[target.id] ?? 1) - 1)
            fileUploads[target.id] = remaining == 0 ? nil : remaining
            let command = "airship " + Shell.join(CLIArgs.full(args, host: target.host))
            guard reply.succeeded else {
                fileTransfers[target.id] = FileTransfer(message: reply.error?.message ?? "Upload failed", busy: remaining > 0, hint: reply.error?.hint ?? "Check the host connection and drop the files again.", command: command, failed: true)
                return
            }
            let paths = (reply.data?["paths"]?.array ?? []).compactMap(\.string)
            guard paths.count == urls.count, paths.allSatisfy({ !$0.isEmpty && !$0.contains(where: \.isNewline) }) else {
                fileTransfers[target.id] = FileTransfer(message: "Upload returned incomplete paths", busy: remaining > 0, hint: "Nothing was typed. Drop the files again.", command: command, failed: true)
                return
            }
            guard active, terminal?.id == target.id, showsTerminal(target), unitForDisplay(target)?.unit_id == owner else {
                fileTransfers[target.id] = FileTransfer(message: "Files ready for \(target.title)", busy: remaining > 0, hint: "The thread changed during the upload. Copy the paths to use them.", command: Shell.join(paths), copyLabel: "Copy paths")
                return
            }
            typeIntoTerminal(paths, target: target, busy: remaining > 0)
        }
    }

    private func typeIntoTerminal(_ paths: [String], target: TermTarget, busy: Bool = false) {
        NotificationCenter.default.post(name: .airshipPasteTerminal, object: DropPaths.typed(paths), userInfo: ["target": target.id])
        fileTransfers[target.id] = FileTransfer(message: "\(paths.count) item\(paths.count == 1 ? "" : "s") added to Terminal", busy: busy)
        NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
        clearFileTransfer(target.id, after: 4)
    }

    private func clearFileTransfer(_ id: String, after delay: TimeInterval) {
        guard let shown = fileTransfers[id] else { return }
        Task {
            try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            if fileTransfers[id] == shown, !shown.busy { fileTransfers[id] = nil }
        }
    }

    private func attachToDraft(_ files: DroppedFiles, target: TermTarget) {
        let local = inventory.first(where: { $0.id == target.host })?.isLocal == true
        var attachments: [URL] = [], folders: [String] = []
        for url in files.urls {
            if local, (try? url.resourceValues(forKeys: [.isDirectoryKey]))?.isDirectory == true { folders.append(url.path) }
            else { attachments.append(url) }
        }
        if !folders.isEmpty, folders.allSatisfy({ !$0.contains(where: \.isNewline) }) {
            let separator = chat.draft.isEmpty || chat.draft.last?.isWhitespace == true ? "" : " "
            chat.draft += separator + DropPaths.typed(folders)
        }
        if !attachments.isEmpty { chat.attachFiles(attachments, target: target, store: self) }
        for image in files.images { chat.attachImage(image, target: target, store: self) }
        NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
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
            let providers = info.itemProviders(for: [.fileURL])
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
