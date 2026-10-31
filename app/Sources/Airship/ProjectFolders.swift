import Foundation
import Observation

struct ProjectFolder: Codable, Equatable, Identifiable {
    var name: String
    var path: String
    var repository = false
    var symlink = false
    var id: String { path }
}

struct ProjectFolderPage: Decodable, Equatable {
    var host: String
    var home: String
    var path: String
    var parent: String?
    var entries: [ProjectFolder]
    var next_cursor: String?
}

enum ProjectFolderPath {
    static func normalized(_ path: String) -> String {
        let absolute = path.hasPrefix("/")
        var parts: [String] = []
        for part in path.split(separator: "/") {
            if part == "." { continue }
            if part == "..", let last = parts.last, last != "..", last != "~" { parts.removeLast() }
            else { parts.append(String(part)) }
        }
        return (absolute ? "/" : "") + parts.joined(separator: "/")
    }

    static func label(_ path: String, home: String? = nil) -> String {
        if path.isEmpty || path == "~" { return "Home" }
        if let home {
            if path == home { return "Home" }
            if path.hasPrefix(home + "/") { return "~" + path.dropFirst(home.count) }
        }
        return path
    }

    static func local(_ host: String, inventory: [InventoryHost]) -> Bool {
        inventory.contains { $0.id == host && $0.isLocal } || (host == "local" && !inventory.contains { $0.id == host && !$0.isLocal })
    }
}

@MainActor @Observable final class ProjectFolders {
    private(set) var host = ""
    private(set) var requestedPath = "~"
    private(set) var page: ProjectFolderPage?
    private(set) var loading = false
    private(set) var failure: Envelope?
    private(set) var command: [String] = []
    private var generation = UUID()

    func invalidate() {
        generation = UUID(); loading = false; page = nil; failure = nil
    }

    func browse(host: String, path: String, runner: any CLIRunner, mock: Bool = false, more: Bool = false) async {
        guard !Task.isCancelled else { return }
        let cursor = more ? page?.next_cursor : nil
        if more && (cursor == nil || loading || self.host != host) { return }
        generation = UUID(); let token = generation
        self.host = host; requestedPath = path.isEmpty ? "~" : path
        if !more { page = nil }
        loading = true; failure = nil
        let args = ["folders", "--path", requestedPath, "--limit", "80"] + (cursor.map { ["--cursor", $0] } ?? [])
        command = CLIArgs.full(args, host: host)
        if mock {
            page = Self.example(host: host, path: requestedPath); loading = false; return
        }
        let result = await runner.run(args, host: host, timeout: 20)
        guard generation == token, !Task.isCancelled else { return }
        loading = false
        guard result.succeeded else { failure = result; return }
        guard let next = result.data(as: ProjectFolderPage.self), next.path.hasPrefix("/"), next.home.hasPrefix("/"),
              host == "local" || next.host == host,
              next.entries.count <= 200, next.entries.allSatisfy({ $0.path.hasPrefix("/") }) else {
            failure = .local("folder_response", "Could not read the folder list", hint: "Refresh the list. If it still fails, update Airship on both machines.")
            return
        }
        if more, var current = page {
            guard current.path == next.path else {
                failure = .local("folder_changed", "The folder changed while browsing", hint: "Refresh the folder to load its current contents.")
                return
            }
            var paths = Set(current.entries.map(\.path))
            current.entries += next.entries.filter { paths.insert($0.path).inserted }
            current.next_cursor = next.next_cursor
            page = current
        } else { page = next }
    }

    static func example(host: String, path: String = "~", empty: Bool = false) -> ProjectFolderPage {
        let home = host == "studio" ? "/fixture/accounts/source-user" : "/fixture/accounts/destination-user"
        let root = path == "~" || path.isEmpty ? home : path
        return ProjectFolderPage(host: host, home: home, path: root, parent: root == "/" ? nil : (root as NSString).deletingLastPathComponent,
                                 entries: empty ? [] : [ProjectFolder(name: "Projects", path: root + "/Projects"), ProjectFolder(name: "Example app", path: root + "/Example app", repository: true), ProjectFolder(name: "Shared", path: root + "/Shared", symlink: true)], next_cursor: nil)
    }

    func preview(_ state: String, host: String) {
        self.host = host; requestedPath = state == "missing" ? "~/Old project" : "~"
        page = Self.example(host: host, empty: state == "empty")
        if state == "loading" { page = nil; loading = true }
        if state == "missing" || state == "unreachable" {
            page = nil
            failure = .local(state == "missing" ? "invalid_value" : "unreachable", state == "missing" ? "This folder is no longer available" : "Could not reach this machine", hint: state == "missing" ? "Choose Home or a registered project, then select an existing folder." : "Check the machine connection, then refresh or choose another machine.")
        }
        command = ["folders", "--host", host, "--path", requestedPath]
    }
}
