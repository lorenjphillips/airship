import Foundation

extension LaunchFolder {
    public var validPath: Bool {
        (path == "~" || path.hasPrefix("~/") || path.hasPrefix("/")) && path.utf8.count <= 512
            && path.rangeOfCharacter(from: .controlCharacters) == nil
    }

    public var name: String { path.split(separator: "/").last.map(String.init) ?? path }
}

public struct FolderPage: Codable, Sendable {
    public struct Entry: Codable, Sendable, Identifiable {
        public let name, path: String
        public let repository, symlink: Bool
        public var id: String { path }
    }

    static let limit = 40
    public let host, home, path: String
    public let parent: String?
    public let entries: [Entry]
    public let truncated: Bool

    func matches(_ machine: String) -> Bool {
        guard host == machine, path.hasPrefix("/"), home.hasPrefix("/"), parent?.hasPrefix("/") != false,
              entries.count <= Self.limit, Set(entries.map(\.path)).count == entries.count else { return false }
        let base = path == "/" ? "/" : path + "/"
        return entries.allSatisfy {
            !["", ".", ".."].contains($0.name) && !$0.name.contains("/") && $0.path == base + $0.name
        }
    }
}

public struct FolderBrowser: Sendable {
    public fileprivate(set) var search = ""
    public fileprivate(set) var page: FolderPage?
    public fileprivate(set) var partial = false
    public fileprivate(set) var error: String?
    fileprivate var prefix = ""

    public var entries: [FolderPage.Entry] {
        (page?.entries ?? []).filter { $0.name.lowercased().hasPrefix(search.lowercased()) }
    }

    public var incomplete: Bool {
        partial || page?.truncated == true || (page != nil && !search.lowercased().hasPrefix(prefix.lowercased()))
    }

    func matches(_ folder: LaunchFolder) -> Bool {
        search.isEmpty || folder.path.localizedCaseInsensitiveContains(search)
    }
}

extension MobileStore {
    public var threadSelection: NewThreadDraft.Selection? {
        threadDraft.resolve(in: launchCatalog, at: Date().timeIntervalSince1970)
    }

    public var threadHosts: [String] { launchCatalog.machines.keys.sorted() }

    public func threadHostLabel(_ id: String) -> String {
        let name = host(id)?.displayName ?? id
        return name == id ? id : "\(name) (\(id))"
    }

    public var threadSuggestions: [RecentSession] {
        guard let id = threadSelection?.folder.host else { return [] }
        return RecentSession.suggestions(in: directory, liveOn: id)
    }

    public var recentFolders: [LaunchFolder] {
        guard let id = threadSelection?.folder.host else { return [] }
        return Array(launchCatalog.recentFolders.lazy.filter { $0.host == id && self.folders.matches($0) }.prefix(8))
    }

    public var projectFolders: [LaunchFolder] {
        guard let id = threadSelection?.folder.host, let machine = launchCatalog.machines[id] else { return [] }
        let recent = Set(recentFolders)
        return machine.projects.map(\.id).filter { !recent.contains($0) && folders.matches($0) }
    }

    public func openThreadDraft(on host: String? = nil) {
        if let host, threadHosts.contains(host) { editThread(.host(host)) }
        warmLaunchCatalog()
    }

    public func editThread(_ edit: NewThreadDraft.Edit) {
        guard !startingThread else { return }
        cancelStart()
        let now = Date().timeIntervalSince1970
        switch edit {
        case .host, .folder:
            let previous = threadDraft.resolve(in: launchCatalog, at: now)?.folder
            threadDraft.edit(edit, in: launchCatalog, at: now)
            let current = threadDraft.resolve(in: launchCatalog, at: now)?.folder
            if previous != current {
                cancelFolderRead()
                folders = FolderBrowser(search: previous?.host == current?.host ? folders.search : "")
            }
        default: threadDraft.edit(edit, in: launchCatalog, at: now)
        }
    }

    public func searchFolders(_ query: String) {
        for case let .folders(host, prefix) in reads.loading where !query.lowercased().hasPrefix(prefix.lowercased()) {
            reads.cancel(host: host, kind: .folders, request: .folders(host: host, prefix: prefix))
        }
        folders.search = query
        folders.error = nil
    }

    public var folderAvailability: Availability {
        guard let id = threadSelection?.folder.host else { return .idle }
        let state = availability(of: .foldersRead, on: id)
        guard state == .available else { return state }
        guard (host(id)?.stale_s ?? 0) == 0 else { return .stale }
        let loading = reads.loading.contains {
            guard case .folders(let host, _) = $0 else { return false }
            return host == id
        }
        return loading ? .loading : .available
    }

    public var canBrowse: Bool {
        guard let folder = threadSelection?.folder, folderAvailability == .available else { return false }
        return (try? CompanionRequest<FolderPage>.folders(folder, prefix: folders.search)) != nil
    }

    public func cancelFolderRead() {
        for case let .folders(host, prefix) in reads.loading {
            reads.cancel(host: host, kind: .folders, request: .folders(host: host, prefix: prefix))
        }
    }

    func reconcileFolders() {
        for case let .folders(id, prefix) in reads.loading where availability(of: .foldersRead, on: id) != .available
            || (host(id)?.stale_s ?? 0) > 0 {
            reads.cancel(host: id, kind: .folders, request: .folders(host: id, prefix: prefix))
        }
        if !capabilities.contains(.foldersRead), folders.page != nil {
            folders = FolderBrowser(search: folders.search)
        }
    }

    public func browseFolder(_ path: String? = nil) {
        guard let current = threadSelection?.folder else { return }
        if let path {
            searchFolders("")
            editThread(.folder(LaunchFolder(host: current.host, path: path)))
        }
        guard canBrowse, let client, let folder = threadSelection?.folder else { return }
        if threadDraft.path == nil { editThread(.folder(folder)) }
        let prefix = folders.search
        folders.error = nil
        let request = MobileReads.Request.folders(host: folder.host, prefix: prefix)
        let ticket = reads.start(host: folder.host, kind: .folders, request: request) { [weak self] in
            let result = try? await client.request(.folders(folder, prefix: prefix))
            guard let self, !Task.isCancelled, self.threadSelection?.folder == folder else { return }
            guard let result, result.value.matches(folder.host) else {
                self.folders.error = "Couldn’t read this folder. Check the path or try Home."
                return
            }
            self.folders.page = result.value
            self.folders.partial = result.partial != nil
            self.folders.prefix = prefix
        }
        if ticket == nil { folders.error = "Other reads are in progress. Try again shortly." }
    }
}
