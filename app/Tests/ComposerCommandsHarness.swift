import Foundation

@main struct ComposerCommandsHarness {
    static func main() throws {
        var checks = 0
        func check(_ value: @autoclosure () -> Bool, _ message: String) {
            checks += 1; if !value() { fatalError(message) }
        }
        let rows: [ComposerCommand] = [
            .init(name: "review-changes", description: "Review", argument_hint: "[path]", source: "project", group: "skill", invocation: "$review-changes"),
            .init(name: "resume", description: "Resume", behavior: "unsupported"),
            .init(name: "review", description: "Review current patch"),
            .init(name: "release", description: "Release notes", source: "user", group: "skill"),
        ]
        check(ComposerMatch.query("/") == "", "open bare slash")
        check(ComposerMatch.query("/rvch") == "rvch", "partial query")
        for text in ["text /review", " /review", "line\n/review", "/review path", "/review\n", "", "/review "] {
            check(ComposerMatch.query(text) == nil, "do not complete mid-message or arguments")
        }
        check(ComposerMatch.filter(rows, "").map(\.name) == rows.map(\.name), "native order")
        check(ComposerMatch.filter(rows, "review").map(\.name) == ["review", "review-changes"], "exact before prefix")
        check(ComposerMatch.filter(rows, "REVIEW").first?.name == "review", "case insensitive")
        check(ComposerMatch.filter(rows, "rvch").map(\.name) == ["review-changes"], "fuzzy subsequence")
        check(ComposerMatch.filter(rows, "zz").isEmpty, "no matches")
        check(ComposerMatch.filter(rows, "re").map(\.name) == rows.map(\.name), "stable prefix order")
        let skill = ComposerMatch.command("/review-changes  \"path with spaces\"\nnext", in: rows)
        check(skill?.source == "project", "exact command lookup")
        check(ComposerMatch.nativeText("/review-changes  \"path with spaces\"\nnext", command: skill) == "$review-changes  \"path with spaces\"\nnext", "preserve argument suffix exactly")
        check(ComposerMatch.command("prose /review", in: rows) == nil, "no mid-message transformation")
        check(ComposerMatch.command("/review-other", in: rows) == nil, "no partial dispatch")
        check(ComposerMatch.nativeText("/unknown a", command: nil) == "/unknown a", "unknown command remains exact")
        check(ComposerMatch.command("/resume", in: rows)?.behavior == "unsupported", "session command is unavailable in Chat")
        let tolerant = try JSONDecoder().decode(ComposerCommand.self, from: Data(#"{"name":"test","unknown":true}"#.utf8))
        check(tolerant.behavior == "unsupported", "unknown behavior fails closed")
        check(tolerant.invocation == "/test", "missing native prefix defaults")
        check(tolerant.description.isEmpty, "missing fields tolerated")
        check(rows[0].section == "Skills" && rows[1].section == "Runtime commands", "group headings")
        print("\(checks) composer checks passed")
    }
}
