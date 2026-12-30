import Foundation

struct ComposerCommand: Decodable, Identifiable, Equatable {
    var name: String = ""
    var description: String = ""
    var argument_hint: String = ""
    var source: String = "built-in"
    var group: String = "builtin"
    var behavior: String = "unsupported"
    var invocation: String = ""
    var id: String { name }
    init(name: String, description: String, argument_hint: String = "", source: String = "built-in", group: String = "builtin", behavior: String = "send", invocation: String = "") {
        self.name = name; self.description = description; self.argument_hint = argument_hint; self.source = source
        self.group = group; self.behavior = behavior; self.invocation = invocation.isEmpty ? "/" + name : invocation
    }
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = (try? c.decode(String.self, forKey: .name)) ?? ""
        description = (try? c.decode(String.self, forKey: .description)) ?? ""
        argument_hint = (try? c.decode(String.self, forKey: .argument_hint)) ?? ""
        source = (try? c.decode(String.self, forKey: .source)) ?? "built-in"
        group = (try? c.decode(String.self, forKey: .group)) ?? "custom"
        behavior = (try? c.decode(String.self, forKey: .behavior)) ?? "unsupported"
        invocation = (try? c.decode(String.self, forKey: .invocation)) ?? "/" + name
    }
    private enum CodingKeys: String, CodingKey { case name, description, argument_hint, source, group, behavior, invocation }
    var section: String { group == "builtin" ? "Runtime commands" : group == "skill" ? "Skills" : "Custom commands" }
}

struct ComposerCommandPage: Decodable { var commands: [ComposerCommand]?; var mid_message: Bool? }

enum ComposerMatch {
    static func query(_ draft: String) -> String? {
        guard draft.hasPrefix("/"), !draft.contains(where: \.isWhitespace) else { return nil }
        return String(draft.dropFirst())
    }
    static func filter(_ rows: [ComposerCommand], _ query: String) -> [ComposerCommand] {
        let q = query.lowercased()
        func rank(_ name: String) -> Int? {
            let n = name.lowercased()
            if q.isEmpty || n == q { return 0 }
            if n.hasPrefix(q) { return 1 }
            var cursor = n.startIndex
            for char in q {
                guard let found = n[cursor...].firstIndex(of: char) else { return nil }
                cursor = n.index(after: found)
            }
            return 2
        }
        return rows.enumerated().compactMap { index, row -> (Int, Int, ComposerCommand)? in
            guard let score = rank(row.name) else { return nil }; return (score, index, row)
        }.sorted { ($0.0, $0.1) < ($1.0, $1.1) }.map(\.2)
    }
    static func command(_ text: String, in rows: [ComposerCommand]) -> ComposerCommand? {
        guard text.hasPrefix("/") else { return nil }
        let name = String(text.dropFirst().prefix { !$0.isWhitespace })
        return rows.first { $0.name == name }
    }
    static func completion(_ matches: [ComposerCommand], selected: Int) -> ComposerCommand? {
        guard matches.indices.contains(selected), matches[selected].behavior != "unsupported" else { return nil }
        return matches[selected]
    }
    static func nativeText(_ text: String, command: ComposerCommand?) -> String {
        guard let command else { return text }
        return command.invocation + text.dropFirst(command.name.count + 1)
    }
}

