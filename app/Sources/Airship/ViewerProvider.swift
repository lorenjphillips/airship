import Foundation
import Darwin
import Synchronization
import ImageIO
import AppKit
import PDFKit

struct ViewerLocation: Hashable, Codable, Sendable {
    let host: String
    let path: String
    let local: Bool
    var name: String { (path as NSString).lastPathComponent }
    var reference: String { local ? path : host + ":" + path }
    var valid: Bool { !host.isEmpty && host.utf8.count <= 4096 && path.hasPrefix("/") && path.utf8.count <= 4096 && !path.contains("\0") }
}

enum ViewerKind: String, Sendable { case source, text, markdown, image, pdf, binary }

struct ViewerToken: Sendable {
    let range: NSRange
    let kind: Int
}

struct ViewerPage: Sendable {
    let location: ViewerLocation
    let revision: String
    let size: Int64
    let offset: Int64
    let count: Int
    let kind: ViewerKind
    let text: String
    let tokens: [ViewerToken]
    let data: Data
    let image: CGImage?
    let dimensions: String
    let markdown: ViewerMarkup?
    let pdf: ViewerPDFLease?
    var end: Int64 { offset + Int64(count) }
    var cost: Int { data.count + text.utf8.count * 2 + tokens.count * 32 + (markdown.map { $0.text.utf8.count * 2 + $0.spans.count * 48 } ?? 0) + (image.map { $0.bytesPerRow * $0.height } ?? 0) }
    var interval: String { "Bytes \(offset)–\(end) of \(size) · selection and find in this page" }
}

enum ViewerFailure: Error, LocalizedError, Sendable {
    case unavailable, busy, timeout, invalid, changed, io(String), unsupported
    var errorDescription: String? {
        switch self {
        case .unavailable: return "Remote file reading is unavailable in this version. Copy the host path to use it on that host."
        case .busy: return "File workers are busy. Retry when pending reads finish."
        case .timeout: return "The file did not respond within three seconds. Retry when its volume is available."
        case .invalid: return "This file path or byte position is invalid."
        case .changed: return "The file changed during reading. Refresh when it is stable."
        case .io(let message): return message
        case .unsupported: return "This item is not a regular file. Its contents cannot be previewed."
        }
    }
}

protocol ViewerContentProvider: Sendable {
    func read(_ location: ViewerLocation, offset: Int64) async -> Result<ViewerPage, ViewerFailure>
}

final class ViewerReadCompletion: Sendable {
    private struct State {
        var continuation: CheckedContinuation<Result<ViewerPage, ViewerFailure>, Never>?
        var timer: DispatchWorkItem?
    }
    private let state = Mutex(State())
    init(_ continuation: CheckedContinuation<Result<ViewerPage, ViewerFailure>, Never>) { state.withLock { $0.continuation = continuation } }
    func arm(timeout: Double) {
        let timer = DispatchWorkItem { [weak self] in self?.finish(.failure(.timeout)) }
        state.withLock { $0.timer = timer }
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + timeout, execute: timer)
    }
    func finish(_ result: Result<ViewerPage, ViewerFailure>) {
        let continuation = state.withLock { value in let old = value.continuation; value.continuation = nil; value.timer?.cancel(); value.timer = nil; return old }
        continuation?.resume(returning: result)
    }
}

final class LocalFileProvider: ViewerContentProvider, Sendable {
    static let pageSize = 65_536
    static let mediaLimit = 8 * 1024 * 1024
    private let admitted = Mutex(0)
    private let timeout: Double
    private let loadPage: @Sendable (ViewerLocation, Int64) throws -> ViewerPage
    init(timeout: Double = 3, load: @escaping @Sendable (ViewerLocation, Int64) throws -> ViewerPage = { try LocalFileProvider.load($0, offset: $1) }) {
        self.timeout = timeout; loadPage = load
    }
    private let queue = DispatchQueue(label: "airship.viewer.read", qos: .userInitiated, attributes: .concurrent)

    func read(_ location: ViewerLocation, offset: Int64) async -> Result<ViewerPage, ViewerFailure> {
        guard !Task.isCancelled else { return .failure(.busy) }
        guard location.local else { return .failure(.unavailable) }
        guard location.valid, offset >= 0 else { return .failure(.invalid) }
        let accepted = admitted.withLock { count in guard count < 2 else { return false }; count += 1; return true }
        guard accepted else { return .failure(.busy) }
        return await withCheckedContinuation { continuation in
            let completion = ViewerReadCompletion(continuation)
            completion.arm(timeout: timeout)
            queue.async {
                let result: Result<ViewerPage, ViewerFailure>
                do { result = .success(try self.loadPage(location, offset)) }
                catch let failure as ViewerFailure { result = .failure(failure) }
                catch { result = .failure(.io(error.localizedDescription)) }
                self.admitted.withLock { $0 -= 1 }
                completion.finish(result)
            }
        }
    }

    static func fingerprint(_ value: stat) -> String {
        "\(value.st_dev):\(value.st_ino):\(value.st_size):\(value.st_mtimespec.tv_sec):\(value.st_mtimespec.tv_nsec):\(value.st_ctimespec.tv_sec):\(value.st_ctimespec.tv_nsec)"
    }

    static func load(_ location: ViewerLocation, offset requested: Int64) throws -> ViewerPage {
        guard !Thread.isMainThread else { throw ViewerFailure.io("File reading requires a background worker.") }
        let descriptor = open(location.path, O_RDONLY | O_NONBLOCK | O_CLOEXEC)
        guard descriptor >= 0 else { throw ViewerFailure.io(String(cString: strerror(errno))) }
        let handle = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
        defer { try? handle.close() }
        var before = stat()
        guard fstat(descriptor, &before) == 0 else { throw ViewerFailure.io("Could not inspect this file.") }
        guard before.st_mode & S_IFMT == S_IFREG else { throw ViewerFailure.unsupported }
        let revision = fingerprint(before), size = max(0, before.st_size)
        let head = try handle.read(upToCount: 16) ?? Data()
        let kind = ViewerRegistry.kind(location.path, head: head)
        let media = kind == .image || kind == .pdf
        let offset = media ? 0 : min(requested, max(0, size - 1))
        let utf16LE = head.starts(with: [0xFF, 0xFE]), utf16BE = head.starts(with: [0xFE, 0xFF])
        let utf16 = utf16LE || utf16BE
        var aligned = utf16 ? offset - offset % 2 : offset
        if !media, aligned > 0 {
            if utf16 {
                try handle.seek(toOffset: UInt64(aligned))
                let pair = Array(try handle.read(upToCount: 2) ?? Data())
                if pair.count == 2 {
                    let scalar = utf16LE ? UInt16(pair[0]) | UInt16(pair[1]) << 8 : UInt16(pair[0]) << 8 | UInt16(pair[1])
                    if (0xDC00...0xDFFF).contains(scalar), aligned >= 2 { aligned -= 2 }
                }
            } else {
                for _ in 0..<3 {
                    try handle.seek(toOffset: UInt64(aligned))
                    guard let byte = (try handle.read(upToCount: 1))?.first, byte & 0xC0 == 0x80, aligned > 0 else { break }
                    aligned -= 1
                }
            }
        }
        try handle.seek(toOffset: UInt64(aligned))
        let limit = media ? (size <= mediaLimit ? Int(size) : 0) : pageSize
        var bytes = try handle.read(upToCount: limit) ?? Data()
        var actual = aligned
        if !media, !utf16 {
            if actual > 0 {
                while let byte = bytes.first, byte & 0xC0 == 0x80 { bytes.removeFirst(); actual += 1 }
            }
            if actual + Int64(bytes.count) < size {
                for _ in 0..<3 {
                    if String(data: bytes, encoding: .utf8) != nil { break }
                    if !bytes.isEmpty { bytes.removeLast() }
                }
            }
        }
        if utf16, bytes.count >= 2, actual + Int64(bytes.count) < size {
            let tail = Array(bytes.suffix(2))
            let scalar = utf16LE ? UInt16(tail[0]) | UInt16(tail[1]) << 8 : UInt16(tail[0]) << 8 | UInt16(tail[1])
            if (0xD800...0xDBFF).contains(scalar) { bytes.removeLast(2) }
        }
        var after = stat()
        guard fstat(descriptor, &after) == 0, fingerprint(after) == revision else { throw ViewerFailure.changed }
        let encoding: String.Encoding = utf16LE ? .utf16LittleEndian : utf16BE ? .utf16BigEndian : .utf8
        var text = media ? "" : String(data: bytes, encoding: encoding) ?? ""
        if text.hasPrefix("\u{FEFF}") { text.removeFirst() }
        let finalKind = !media && ((!bytes.isEmpty && text.isEmpty) || (!utf16 && bytes.contains(0))) ? .binary : kind
        let image = kind == .image ? ViewerRegistry.thumbnail(bytes) : nil
        let dimensions = image.map { "\($0.width) × \($0.height) preview pixels" } ?? ""
        let markdown = kind == .markdown && actual == 0 && Int64(bytes.count) == size ? ViewerMarkup.render(text) : nil
        let candidatePDF = kind == .pdf && !bytes.isEmpty ? PDFDocument(data: bytes) : nil
        let pdf = candidatePDF.flatMap { document -> ViewerPDFLease? in
            guard document.pageCount > 0, document.pageCount <= 100 else { return nil }
            for index in 0..<document.pageCount {
                for annotation in document.page(at: index)?.annotations ?? [] { annotation.isReadOnly = true }
            }
            return ViewerPDFLease(document)
        }
        return ViewerPage(location: location, revision: revision, size: size, offset: actual, count: bytes.count, kind: finalKind,
                          text: finalKind == .binary ? "" : text, tokens: finalKind == .source ? ViewerRegistry.tokens(text) : [],
                          data: media ? bytes : Data(), image: image, dimensions: dimensions, markdown: markdown, pdf: pdf)
    }
}

struct RemoteUnavailableProvider: ViewerContentProvider {
    func read(_ location: ViewerLocation, offset: Int64) async -> Result<ViewerPage, ViewerFailure> { .failure(.unavailable) }
}

enum ViewerRegistry {
    static func kind(_ path: String, head: Data) -> ViewerKind {
        if head.starts(with: Array("%PDF-".utf8)) { return .pdf }
        if head.starts(with: [137, 80, 78, 71]) || head.starts(with: [255, 216, 255]) || head.starts(with: Array("GIF8".utf8)) || head.starts(with: [73, 73, 42, 0]) { return .image }
        let ext = (path as NSString).pathExtension.lowercased()
        if ["md", "markdown"].contains(ext) { return .markdown }
        if ["swift", "rs", "json", "js", "ts", "py", "sh", "yaml", "yml", "c", "h", "css", "toml"].contains(ext) { return .source }
        return .text
    }

    static func thumbnail(_ data: Data) -> CGImage? {
        guard !data.isEmpty, let source = CGImageSourceCreateWithData(data as CFData, [kCGImageSourceShouldCache: false] as CFDictionary) else { return nil }
        return CGImageSourceCreateThumbnailAtIndex(source, 0, [kCGImageSourceCreateThumbnailFromImageAlways: true, kCGImageSourceThumbnailMaxPixelSize: 2048, kCGImageSourceCreateThumbnailWithTransform: true, kCGImageSourceShouldCacheImmediately: true] as CFDictionary)
    }

    static func tokens(_ text: String) -> [ViewerToken] {
        let patterns = [#"\b(?:let|var|func|fn|struct|enum|class|impl|pub|return|if|else|guard|for|while|import|use|async|await|throw|try|true|false|null|nil|self|Self|const)\b"#, #"\b[0-9]+(?:\.[0-9]+)?\b"#, #"\"(?:[^\"\\\n]|\\.)*\""#, #"//[^\n]*"#]
        var result: [ViewerToken] = []
        for (kind, pattern) in patterns.enumerated() {
            guard let regex = try? NSRegularExpression(pattern: pattern) else { continue }
            for match in regex.matches(in: text, range: NSRange(text.startIndex..., in: text)).prefix(4096 - result.count) {
                result.append(ViewerToken(range: match.range, kind: kind))
            }
        }
        return result
    }
}

actor DocumentRepository {
    private let local: any ViewerContentProvider
    private let remote: any ViewerContentProvider
    private var pages: [String: ViewerPage] = [:]
    private var order: [String] = []
    private(set) var bytes = 0
    init(local: any ViewerContentProvider = LocalFileProvider(), remote: any ViewerContentProvider = RemoteUnavailableProvider()) { self.local = local; self.remote = remote }
    func cached(_ location: ViewerLocation, offset: Int64) -> ViewerPage? {
        guard let key = order.reversed().first(where: { pages[$0]?.location == location && pages[$0]?.offset == offset }), let page = pages[key] else { return nil }
        order.removeAll { $0 == key }; order.append(key)
        return page
    }
    func read(_ location: ViewerLocation, offset: Int64) async -> Result<ViewerPage, ViewerFailure> {
        let result = await (location.local ? local : remote).read(location, offset: offset)
        if case .success(let page) = result {
            let key = location.host + "\0" + location.path + "\0" + page.revision + "\0\(page.offset)"
            if let old = pages.removeValue(forKey: key) { bytes -= old.cost }
            order.removeAll { $0 == key }
            pages[key] = page; bytes += page.cost; order.append(key)
            while order.count > 32 || bytes > 8 * 1024 * 1024 {
                let first = order.removeFirst()
                if let old = pages.removeValue(forKey: first) { bytes -= old.cost }
            }
        }
        return result
    }
    func clear() { pages.removeAll(); order.removeAll(); bytes = 0 }
}

final class ViewerPDFLease: Sendable {
    private let value: Mutex<PDFDocument?>
    init(_ document: sending PDFDocument) { value = Mutex(document) }
    @MainActor func document() -> PDFDocument? { value.withLock { $0 } }
}
