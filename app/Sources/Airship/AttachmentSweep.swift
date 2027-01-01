import Foundation
import Darwin

struct AttachmentFolder: Sendable {
    let shared: URL
    let copies: URL

    init(shared: URL, owner: String) {
        self.shared = shared
        copies = shared.appendingPathComponent(owner + ".copies", isDirectory: true)
    }

    func contains(_ url: URL) -> Bool {
        url.path.hasPrefix(shared.path + "/")
            || url.resolvingSymlinksInPath().path.hasPrefix(shared.resolvingSymlinksInPath().path + "/")
    }

    func releases(_ path: String) -> Bool {
        [shared.path, copies.path].contains(URL(fileURLWithPath: path, isDirectory: false).deletingLastPathComponent().path)
    }
}

struct AttachmentSweep: Sendable {
    static let age: TimeInterval = 30 * 86_400
    static let interval: TimeInterval = 3600
    static let maxEntries = 10_000
    static let maxRemovals = 200

    let folder: AttachmentFolder
    let cutoff: Date
    let references: Set<String>

    func run() -> Int {
        let directory = folder.copies
        guard [folder.shared, directory].allSatisfy({ status($0.path).map { $0.st_mode & S_IFMT == S_IFDIR } == true }),
              let entries = FileManager.default.enumerator(at: directory, includingPropertiesForKeys: nil, options: .skipsSubdirectoryDescendants) else { return 0 }
        let root = directory.resolvingSymlinksInPath()
        let kept = referencedNames(root)
        var seen = 0, removed = 0
        while seen < Self.maxEntries, removed < Self.maxRemovals, let entry = entries.nextObject() as? URL {
            seen += 1
            let name = entry.lastPathComponent
            if !kept.contains(name), remove(root.appendingPathComponent(name), in: root) { removed += 1 }
        }
        return removed
    }

    private func referencedNames(_ root: URL) -> Set<String> {
        var names = Set<String>()
        for path in references {
            for (path, parent) in [(path, folder.copies.path), (URL(fileURLWithPath: path, isDirectory: false).resolvingSymlinksInPath().path, root.path)]
            where path.hasPrefix(parent + "/") {
                if let name = path.dropFirst(parent.count + 1).split(separator: "/").first { names.insert(String(name)) }
            }
        }
        return names
    }

    private func remove(_ url: URL, in root: URL) -> Bool {
        guard let info = status(url.path), Double(info.st_mtimespec.tv_sec) < cutoff.timeIntervalSince1970,
              url.resolvingSymlinksInPath().deletingLastPathComponent().path == root.path else { return false }
        switch info.st_mode & S_IFMT {
        case S_IFREG: return unlink(url.path) == 0
        case S_IFDIR where UUID(uuidString: url.lastPathComponent) != nil:
            return (try? FileManager.default.removeItem(at: url)) != nil
        default: return false
        }
    }

    private func status(_ path: String) -> stat? {
        var info = stat()
        return lstat(path, &info) == 0 ? info : nil
    }
}

extension AirshipStore {
    @discardableResult func sweepAttachments(now: Date = Date()) -> Task<Int, Never>? {
        let session = chat
        guard !mock, session.durableDrafts, session.sweptAt.map({ now.timeIntervalSince($0) >= AttachmentSweep.interval }) != false else { return nil }
        session.sweptAt = now
        guard savedDraft() != nil || sessionPreferences.object(forKey: Self.draftKey) == nil else { return nil }
        session.drafts.configure(durable: true)
        guard var references = session.drafts.referencedPaths() else { return nil }
        for (_, unit) in units {
            for message in unit.queue?.messages ?? [] { references.formUnion((message.attachments ?? []).compactMap(\.host_path)) }
        }
        let sweep = AttachmentSweep(folder: session.attachmentFolder, cutoff: now.addingTimeInterval(-AttachmentSweep.age), references: references)
        return Task { await session.attachmentWorker.perform { sweep.run() } }
    }
}
