import Foundation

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
    var truncated: Bool?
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
