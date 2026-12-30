import Foundation
import ImageIO
import Observation
import UniformTypeIdentifiers

enum AttachmentJob: Hashable {
    case draft(String), terminal(String)
}

@MainActor @Observable final class AttachmentJobs {
    private var active: Set<AttachmentJob> = []

    func contains(_ job: AttachmentJob) -> Bool { active.contains(job) }

    func start(_ job: AttachmentJob) -> Bool {
        guard active.count < 4 else { return false }
        return active.insert(job).inserted
    }

    func end(_ job: AttachmentJob) { active.remove(job) }
}

struct AttachmentIssue: Error {
    let message: String
    let hint: String

    var envelope: Envelope { .local("attachment_type_unsupported", message, hint: hint) }
    static let limit = Self(message: "Attachment limit reached", hint: "Use up to 10 files, 20 MiB each and 50 MiB total.")
    static let selectionLimit = Self(message: "Too many items to prepare at once", hint: "Select up to 64 paths or images, with up to 20 MiB of pasted image data per selection.")
    static let busy = Self(message: "Attachments are being prepared", hint: "Wait for preparation to finish, then add the remaining items.")
    static let image = Self(message: "Could not save pasted image", hint: "Use a PNG under 20 MiB or save the image as a file and attach it.")
}

struct PreparedAttachments: Sendable {
    var files: [DraftAttachment] = []
    var folders: [String] = []
    var issues: [AttachmentIssue] = []

    var failure: AttachmentIssue? {
        guard let first = issues.first else { return nil }
        guard issues.count > 1 else { return first }
        var messages = Set<String>(), hints = Set<String>()
        let message = issues.map(\.message).filter { messages.insert($0).inserted }.joined(separator: "\n")
        let hint = issues.map(\.hint).filter { hints.insert($0).inserted }.joined(separator: " ")
        return AttachmentIssue(message: message, hint: hint)
    }
}

struct AttachmentWorker: Sendable {
    static let maxItems = 64
    static let maxFileBytes = 20 * 1024 * 1024
    static let maxDraftBytes = 50 * 1024 * 1024
    static let maxFiles = 10
    private static let maxPixels = 24 * 1024 * 1024
    let queue: DispatchQueue

    init(queue: DispatchQueue = DispatchQueue(label: "airship.attachments", qos: .userInitiated)) {
        self.queue = queue
    }

    func perform<T: Sendable>(_ work: @escaping @Sendable () -> T) async -> T {
        await withCheckedContinuation { continuation in
            queue.async { continuation.resume(returning: work()) }
        }
    }

    static func prepare(_ selection: DroppedFiles, existing: [DraftAttachment], localFolders: Bool, directory: URL) -> PreparedAttachments {
        var result = PreparedAttachments()
        var seen = Set(existing.map(\.path))
        var count = existing.count
        var bytes = existing.reduce(0) { $0 + $1.size }

        func admit(_ size: Int) throws {
            guard count < maxFiles, size <= maxFileBytes, bytes + size <= maxDraftBytes else { throw AttachmentIssue.limit }
        }

        func append(_ url: URL, size: Int, image: Bool) {
            let thumbnail = image ? CGImageSourceCreateWithURL(url as CFURL, imageOptions).flatMap(preview) : nil
            result.files.append(DraftAttachment(path: url.path, name: url.lastPathComponent, size: size,
                                                kind: image ? "image" : "file", thumbnail: thumbnail))
            count += 1
            bytes += size
        }

        for url in selection.urls where url.isFileURL && seen.insert(url.path).inserted {
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            do {
                let info = try url.resourceValues(forKeys: [.isDirectoryKey, .isRegularFileKey, .fileSizeKey])
                if localFolders && info.isDirectory == true {
                    guard !url.path.contains(where: \.isNewline) else {
                        throw AttachmentIssue(message: "Skipped folder \(String(reflecting: url.lastPathComponent))",
                                              hint: "Rename folders with line breaks to insert their paths.")
                    }
                    result.folders.append(url.path)
                    continue
                }
                guard info.isRegularFile == true else {
                    throw AttachmentIssue(message: "Choose individual files", hint: "Folders are never uploaded as chat attachments.")
                }
                let size = info.fileSize ?? 0
                try admit(size)
                append(url, size: size, image: ["png", "jpg", "jpeg", "gif", "webp"].contains(url.pathExtension.lowercased()))
            } catch {
                result.issues.append(error as? AttachmentIssue ?? AttachmentIssue(
                    message: "Could not read \(String(reflecting: url.lastPathComponent))", hint: "Choose the file again and check its permissions."))
            }
        }
        for image in selection.images {
            do {
                try admit(0)
                let png = try pastedPNG(image)
                try admit(png.count)
                append(try savePNG(png, in: directory), size: png.count, image: true)
            } catch { result.issues.append(error as? AttachmentIssue ?? .image) }
        }
        return result
    }

    static func saveImages(_ images: [Data], in directory: URL) -> [URL]? {
        var saved: [URL] = []
        var bytes = 0
        do {
            for image in images {
                let png = try pastedPNG(image)
                bytes += png.count
                guard bytes <= maxFileBytes else { throw AttachmentIssue.image }
                saved.append(try savePNG(png, in: directory))
            }
            return saved
        } catch {
            for url in saved { try? FileManager.default.removeItem(at: url) }
            return nil
        }
    }

    private static var imageOptions: CFDictionary { [kCGImageSourceShouldCache: false] as CFDictionary }

    private static func withinPixelLimit(_ source: CGImageSource) -> Bool {
        guard let info = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
              let width = info[kCGImagePropertyPixelWidth] as? Int, let height = info[kCGImagePropertyPixelHeight] as? Int,
              width > 0, height > 0 else { return false }
        return width <= maxPixels / height
    }

    private static func preview(_ source: CGImageSource) -> Data? {
        guard withinPixelLimit(source), let thumbnail = CGImageSourceCreateThumbnailAtIndex(source, 0, [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: 40
        ] as CFDictionary) else { return nil }
        return encodePNG(thumbnail)
    }

    private static func pastedPNG(_ data: Data) throws -> Data {
        guard data.count <= maxFileBytes, let source = CGImageSourceCreateWithData(data as CFData, imageOptions),
              withinPixelLimit(source) else { throw AttachmentIssue.image }
        if CGImageSourceGetType(source) as String? == UTType.png.identifier { return data }
        guard let image = CGImageSourceCreateImageAtIndex(source, 0, nil),
              let png = encodePNG(image), png.count <= maxFileBytes else { throw AttachmentIssue.image }
        return png
    }

    private static func encodePNG(_ image: CGImage) -> Data? {
        let bytes = NSMutableData()
        guard let destination = CGImageDestinationCreateWithData(bytes, UTType.png.identifier as CFString, 1, nil) else { return nil }
        CGImageDestinationAddImage(destination, image, nil)
        return CGImageDestinationFinalize(destination) ? bytes as Data : nil
    }

    private static func savePNG(_ data: Data, in directory: URL) throws -> URL {
        let url = directory.appendingPathComponent("Pasted image \(UUID().uuidString).png")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        try data.write(to: url, options: .atomic)
        return url
    }
}

extension DraftAttachment {
    func isUnsupported(by support: AttachmentSupport?) -> Bool {
        support?.files == false || (kind == "image" && support?.images == false)
    }
}
