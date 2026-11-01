import SwiftUI
import AppKit
import UniformTypeIdentifiers

/// A file drop always belongs to the unit and surface selected when the drop began.
enum FileDestination { case chat, terminal }
struct FileDropOwnership {
    let draftScope: String
    let projection: String
    let surface: UUID
    let generation: Int
}
struct PendingFileDrop {
    let urls: [URL]
    let target: TermTarget
    let destination: FileDestination
    let ownership: FileDropOwnership
}
struct ReadyFileBatch: Identifiable {
    let id: String
    let title: String
    var paths: [String]
}
struct FileTransfer {
    var message: String
    var busy = false
    var hint: String?
    var command: String?
    var failed = false
    var copyLabel = "Copy command"
    var readyBatches: [ReadyFileBatch] = []
    var readyPaths: [String] { readyBatches.flatMap(\.paths) }
}

extension AirshipStore {
    func fileDropOwnership(_ target: TermTarget) -> FileDropOwnership {
        FileDropOwnership(draftScope: chat.attachmentScope(target, store: self), projection: chat.projectionIdentity(target, store: self), surface: fileDropSurface, generation: termGeneration)
    }
    @discardableResult func stageFiles(_ urls: [URL], target: TermTarget, destination: FileDestination) -> Task<Void, Never> {
        let ownership = fileDropOwnership(target)
        return Task { await insertFiles(urls, target: target, destination: destination, ownership: ownership) }
    }
    @discardableResult func receiveFiles(_ providers: [NSItemProvider], target: TermTarget, destination: FileDestination) -> Task<Void, Never> {
        let ownership = fileDropOwnership(target)
        return Task {
            let urls = await FileDropProviders.urls(from: providers)
            let images = destination == .chat ? await FileDropProviders.imageData(from: providers) : []
            for data in images { chat.attachImage(data, target: target, store: self, scope: ownership.draftScope) }
            if urls.isEmpty && images.isEmpty {
                if destination == .chat {
                    chat.attachmentFailed(.local("attachment_type_unsupported", "Could not read dropped files", hint: "Try dragging the original files from Finder again."), command: ["help", "send"], target: target, scope: ownership.draftScope)
                } else {
                    let hint = "Try dragging the original files or folders from Finder again."
                    if fileTransfers[target.id]?.busy == true { fileTransfers[target.id]?.hint = "Could not read dropped files. " + hint }
                    else { fileTransfers[target.id] = FileTransfer(message: "Could not read dropped files", hint: hint, command: "airship upload --help", failed: true, readyBatches: fileTransfers[target.id]?.readyBatches ?? []) }
                }
            } else { await insertFiles(urls, target: target, destination: destination, ownership: ownership) }
        }
    }
    func insertFiles(_ urls: [URL], target: TermTarget, destination: FileDestination, ownership: FileDropOwnership? = nil) async {
        let ownership = ownership ?? fileDropOwnership(target)
        if destination == .chat { chat.attachFiles(urls, target: target, store: self, scope: ownership.draftScope); return }
        guard !mock else { return }
        let urls = urls.filter(\.isFileURL)
        guard !urls.isEmpty else { return }
        if fileTransfers[target.id]?.busy == true {
            queuedFileDrops[target.id, default: []].append(PendingFileDrop(urls: urls, target: target, destination: destination, ownership: ownership))
            return
        }
        defer {
            if let next = queuedFileDrops[target.id]?.first {
                queuedFileDrops[target.id]?.removeFirst()
                Task { await insertFiles(next.urls, target: next.target, destination: next.destination, ownership: next.ownership) }
            }
        }
        let remote = inventory.first(where: { $0.id == target.host })?.isLocal != true
        let args = ["upload"] + urls.map(\.path)
        var paths = urls.map(\.path)
        let retainedBatches = fileTransfers[target.id]?.readyBatches ?? []
        if remote {
            fileTransfers[target.id] = FileTransfer(message: "Uploading \(urls.count) item\(urls.count == 1 ? "" : "s") to \(label(target.host))…", busy: true, readyBatches: retainedBatches)
            let scoped = urls.filter { $0.startAccessingSecurityScopedResource() }
            defer { scoped.forEach { $0.stopAccessingSecurityScopedResource() } }
            let reply = await cli.run(args, host: target.host, timeout: 660)
            let command = "airship " + Shell.join(CLIArgs.full(args, host: target.host))
            guard reply.succeeded else {
                fileTransfers[target.id] = FileTransfer(message: reply.error?.message ?? "Upload failed", hint: reply.error?.hint ?? "Check the host connection and drop the files again.", command: command, failed: true, readyBatches: retainedBatches)
                return
            }
            paths = (reply.data?["paths"]?.array ?? []).compactMap(\.string)
            guard paths.count == urls.count, paths.allSatisfy({ !$0.isEmpty }) else {
                fileTransfers[target.id] = FileTransfer(message: "Upload returned incomplete paths", hint: "No paths were inserted. Retry the upload to recover every item.", command: command, failed: true, readyBatches: retainedBatches)
                return
            }
        }
        var ready = retainedBatches
        if let index = ready.firstIndex(where: { $0.id == ownership.projection }) { ready[index].paths += paths }
        else { ready.append(ReadyFileBatch(id: ownership.projection, title: target.title, paths: paths)) }
        let recoveryCommand = ready.count == 1 ? Shell.join(ready[0].paths) : nil
        guard terminalModes[target.id] == true else {
            fileTransfers[target.id] = FileTransfer(message: "Files ready for Terminal", hint: "Terminal was hidden during the upload. Copy the paths to use them.", command: recoveryCommand, copyLabel: "Copy paths", readyBatches: ready)
            return
        }
        guard active, chatVisible, terminal?.id == target.id, ownership.surface == fileDropSurface,
              ownership.generation == termGeneration, ownership.projection == chat.projectionIdentity(target, store: self) else {
            fileTransfers[target.id] = FileTransfer(message: "Files ready for \(target.title)", hint: "The selected conversation changed. Copy the paths to use them.", command: recoveryCommand, copyLabel: "Copy paths", readyBatches: ready)
            return
        }
        NotificationCenter.default.post(name: .airshipPasteTerminal, object: DropPaths.typed(paths))
        fileTransfers[target.id] = FileTransfer(message: "\(paths.count) item\(paths.count == 1 ? "" : "s") added to Terminal", readyBatches: retainedBatches)
        NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
    }
}

/// Shared Finder/Explorer URL decoding. Load in drag order, including folders, before routing the batch.
enum FileDropProviders {
    static let selectionType = "party.airship.file-selection"
    static let types = [selectionType, UTType.fileURL.identifier, UTType.image.identifier, UTType.png.identifier, UTType.tiff.identifier]
    static func urls(from providers: [NSItemProvider]) async -> [URL] {
        var urls: [URL] = []
        for provider in providers {
            if provider.hasItemConformingToTypeIdentifier(selectionType) {
                let data: Data? = await withCheckedContinuation { continuation in
                    provider.loadDataRepresentation(forTypeIdentifier: selectionType) { data, _ in continuation.resume(returning: data) }
                }
                if let data, let paths = try? JSONDecoder().decode([String].self, from: data) {
                    urls += paths.filter { $0.hasPrefix("/") }.map { URL(fileURLWithPath: $0) }
                    continue
                }
            }
            let url: URL? = await withCheckedContinuation { continuation in
                provider.loadItem(forTypeIdentifier: UTType.fileURL.identifier, options: nil) { item, _ in
                    let url: URL?
                    if let value = item as? URL { url = value }
                    else if let data = item as? Data { url = URL(dataRepresentation: data, relativeTo: nil) }
                    else if let value = item as? String { url = URL(string: value) }
                    else { url = nil }
                    continuation.resume(returning: url?.isFileURL == true ? url : nil)
                }
            }
            if let url { urls.append(url) }
        }
        var seen = Set<URL>()
        return urls.filter { seen.insert($0).inserted }
    }
    static func imageData(from providers: [NSItemProvider]) async -> [Data] {
        var images: [Data] = []
        for provider in providers where !provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) {
            guard let type = provider.registeredTypeIdentifiers.first(where: { UTType($0)?.conforms(to: .image) == true }) else { continue }
            let data: Data? = await withCheckedContinuation { continuation in
                provider.loadDataRepresentation(forTypeIdentifier: type) { data, _ in continuation.resume(returning: data) }
            }
            if let data, type == UTType.png.identifier { images.append(data) }
            else if let data, let rep = NSBitmapImageRep(data: data), let png = rep.representation(using: .png, properties: [:]) { images.append(png) }
        }
        return images
    }
    static func provider(path: String, selection: Set<String>) -> NSItemProvider {
        let provider = NSItemProvider(object: URL(fileURLWithPath: path) as NSURL)
        let paths = selection.contains(path) ? selection.sorted() : [path]
        provider.registerDataRepresentation(forTypeIdentifier: selectionType, visibility: .ownProcess) { completion in
            completion(try? JSONEncoder().encode(paths), nil); return nil
        }
        return provider
    }
}

struct FileDropZone: ViewModifier {
    @Environment(AirshipStore.self) private var store
    let target: TermTarget
    let destination: FileDestination
    var preview = false
    var highlightFromComposer = false
    var enabled = true
    @State private var targeted = false
    func body(content: Content) -> some View {
        content.onDrop(of: FileDropProviders.types, isTargeted: $targeted) { providers in
            guard enabled else { return false }
            store.receiveFiles(providers, target: target, destination: destination)
            return true
        }
        .onDisappear { if highlightFromComposer && store.fileDropHover == target.id { store.fileDropHover = nil } }
        .overlay {
            if enabled && (targeted || preview || (highlightFromComposer && store.fileDropHover == target.id)) {
                RoundedRectangle(cornerRadius: 8).strokeBorder(P.accent, lineWidth: 2)
                    .padding(3).overlay(alignment: .top) {
                        Text("Add files to \(target.title)").textStyle(.captionMedium).foregroundStyle(P.accentText)
                            .padding(8).background(P.accentSoft, in: RoundedRectangle(cornerRadius: 7)).padding(8)
                    }.allowsHitTesting(false)
            }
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
                if transfer.command == nil || transfer.copyLabel != "Copy paths" {
                    ForEach(Array(transfer.readyBatches.enumerated()), id: \.element.id) { index, batch in
                        AButton(transfer.readyBatches.count == 1 ? "Copy paths" : "Copy paths · \(index + 1)", kind: .quiet, size: .sm, help: batch.title + "\n" + Shell.join(batch.paths)) { copyText(Shell.join(batch.paths)) }
                    }
                }
            }.accessibilityElement(children: .contain)
        }
    }
}
