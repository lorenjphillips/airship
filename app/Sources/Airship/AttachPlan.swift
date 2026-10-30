import Foundation

struct AttachPlan: Decodable {
    var argv: [String]?
    var env: [String: JSONValue]?
    var cwd: String?

    var command: String? {
        guard let argv, let executable = argv.first, !executable.isEmpty,
              argv.allSatisfy({ !$0.contains("\0") }) else { return nil }
        var statements: [String] = []
        if let cwd {
            guard cwd.hasPrefix("/"), !cwd.contains("\0") else { return nil }
            statements.append("cd " + Shell.q(cwd) + " || exit 1")
        }
        for (key, value) in (env ?? [:]).sorted(by: { $0.key < $1.key }) {
            guard key.range(of: "^[A-Za-z_][A-Za-z0-9_]*$", options: .regularExpression) != nil else { return nil }
            if value.isNull { statements.append("unset " + key) }
            else if let value = value.string, !value.contains("\0") { statements.append("export " + key + "=" + Shell.q(value)) }
            else { return nil }
        }
        statements.append("exec " + Shell.join(argv))
        return statements.joined(separator: "; ")
    }

    static func arguments(for target: TermTarget) -> [String] {
        ["attach", target.target] + (target.isShell ? ["--shell"] : []) + ["--dry-run"]
    }
}
