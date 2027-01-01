import AppKit
import Darwin

final class DropSource: Sendable {
    let url: URL
    let size: Int?
    let folder: Bool
    var inPlace: Bool { folder || (size != nil && handle == nil) }
    private let scoped: Bool
    private let handle: FileHandle?

    init(_ url: URL, capture: Bool = true, promised: Bool = false) {
        self.url = url
        let fresh = capture && !promised && !Self.temporary(url) ? Self.probe(url.path) : nil
        scoped = url.startAccessingSecurityScopedResource()
        let info = try? url.resourceValues(forKeys: [.isDirectoryKey, .isRegularFileKey])
        folder = !promised && info?.isDirectory == true
        guard info?.isRegularFile != false, let file = try? FileHandle(forReadingFrom: url) else {
            size = nil
            handle = nil
            return
        }
        var status = stat()
        guard fstat(file.fileDescriptor, &status) == 0, status.st_mode & S_IFMT == S_IFREG else {
            size = nil
            handle = nil
            return
        }
        size = Int(status.st_size)
        handle = capture && (fresh?.st_dev != status.st_dev || fresh?.st_ino != status.st_ino) ? file : nil
    }

    deinit {
        if scoped { url.stopAccessingSecurityScopedResource() }
    }

    private static func temporary(_ url: URL) -> Bool {
        let roots = [FileManager.default.temporaryDirectory.resolvingSymlinksInPath().path,
                     "/private/var/folders", "/var/folders", "/tmp", "/private/tmp"]
        return [url.path, url.resolvingSymlinksInPath().path].contains { path in
            path.contains("/TemporaryItems/") || roots.contains { path.hasPrefix($0 + "/") }
        }
    }

    private static func probe(_ path: String) -> stat? {
        let fd = Darwin.open(path, O_RDONLY | O_NONBLOCK | O_CLOEXEC)
        guard fd >= 0 else { return nil }
        defer { Darwin.close(fd) }
        var fresh = stat()
        return fstat(fd, &fresh) == 0 ? fresh : nil
    }

    func materialize(in directory: URL, size: Int) throws -> URL {
        guard let handle else { return url }
        let data = try handle.read(upToCount: size + 1) ?? Data()
        guard data.count == size else { throw AttachmentIssue.unreadable(url.lastPathComponent) }
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        var destination = directory.appendingPathComponent(url.lastPathComponent)
        do {
            try data.write(to: destination, options: .withoutOverwriting)
        } catch let error as NSError where error.domain == NSCocoaErrorDomain && error.code == NSFileWriteFileExistsError {
            let suffix = url.pathExtension.isEmpty ? "" : "." + url.pathExtension
            destination = directory.appendingPathComponent(url.deletingPathExtension().lastPathComponent + "-" + UUID().uuidString + suffix)
            try data.write(to: destination, options: .withoutOverwriting)
        }
        return destination
    }
}

extension AttachmentIssue {
    static func unreadable(_ name: String) -> Self {
        Self(message: "Could not read \(String(reflecting: name))", hint: "Save the file in a folder you can open and drop it again.")
    }
}

struct DropBatch: Sendable {
    var sources: [DropSource] = []
    var images: [Data] = []
    var issues: [AttachmentIssue] = []
}

@MainActor final class DropCapture {
    var inPlace: Bool { batch.sources.allSatisfy(\.inPlace) && batch.images.isEmpty && receivers.isEmpty }
    private var batch: DropBatch
    private var incoming: URL?
    private var deliveries: AsyncStream<Result<DropSource, AttachmentIssue>>?
    private var timeout: Task<Void, Never>?
    private var expected = 0
    private let receivers: [NSFilePromiseReceiver]

    init(_ files: DroppedFiles, in directory: URL, remaining: Int, capture: Bool = true) {
        batch = DropBatch(sources: files.urls.map { DropSource($0, capture: capture) }, images: files.images)
        receivers = files.promises
        guard !receivers.isEmpty else { return }
        guard receivers.reduce(0, { $0 + max(1, $1.fileTypes.count) }) <= remaining else {
            batch.issues.append(.limit)
            return
        }
        let folder = directory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        do {
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        } catch {
            batch.issues.append(.unreadable("promised file"))
            return
        }
        incoming = folder
        let (stream, writer) = AsyncStream<Result<DropSource, AttachmentIssue>>.makeStream(bufferingPolicy: .bufferingOldest(AttachmentWorker.maxFiles))
        deliveries = stream
        let queue = OperationQueue()
        queue.maxConcurrentOperationCount = 1
        for receiver in receivers {
            receiver.receivePromisedFiles(atDestination: folder, options: [:], operationQueue: queue) { url, error in
                guard error == nil, url.deletingLastPathComponent().resolvingSymlinksInPath().path == folder.resolvingSymlinksInPath().path else {
                    writer.yield(.failure(.unreadable(url.lastPathComponent)))
                    return
                }
                writer.yield(.success(DropSource(url, promised: true)))
            }
            expected += max(1, receiver.fileNames.count, receiver.fileTypes.count)
        }
        timeout = Task {
            try? await Task.sleep(for: .seconds(60))
            writer.finish()
        }
    }

    func resolve(_ providers: [NSItemProvider]) async -> DropBatch {
        defer {
            timeout?.cancel()
            if let incoming { try? FileManager.default.removeItem(at: incoming) }
        }
        for provider in providers {
            let source: DropSource? = await withCheckedContinuation { continuation in
                _ = provider.loadObject(ofClass: URL.self) { url, _ in
                    continuation.resume(returning: url.flatMap { $0.isFileURL ? DropSource($0) : nil })
                }
            }
            if let source { batch.sources.append(source) }
            else { batch.issues.append(.unreadable(provider.suggestedName ?? "dropped file")) }
        }
        if let deliveries {
            for await result in deliveries {
                switch result {
                case .success(let source): batch.sources.append(source)
                case .failure(let issue): batch.issues.append(issue)
                }
                expected -= 1
                if expected == 0 || batch.sources.count >= AttachmentWorker.maxFiles { break }
            }
            if expected > 0 { batch.issues.append(.unreadable(receivers.flatMap(\.fileNames).last ?? "promised file")) }
        }
        return batch
    }
}
