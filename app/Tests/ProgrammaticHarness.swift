import Foundation

@main struct ProgrammaticHarness {
    static func main() throws {
        func unit(_ name: String, role: String = "agent", parent: String? = nil, kind: String = "session", runtime: String? = "example", activity: String = "working") -> Unit {
            Unit(name: name, role: role, kind: kind, runtime: runtime, activity: activity, parent: parent)
        }
        let root = unit("root", role: "orchestrator")
        let agent = unit("worker", parent: "root")
        let lane = unit("check", role: "lane", parent: "worker", kind: "command", runtime: nil)
        let tree = SessionTree(units: [lane, agent, root], host: "host-a")
        let closed = tree.rows(expanded: [])
        precondition(closed.count == 1 && closed[0].childCount == 1)
        let opened = tree.rows(expanded: ["host-a:root", "host-a:worker"])
        precondition(opened.map(\.unit.displayName) == ["root", "worker", "check"])
        precondition(opened.map(\.depth) == [0, 1, 2])
        precondition(tree.parent(of: "check") == "worker")
        precondition(tree.rows(expanded: ["host-a:root"]).map(\.unit.displayName) == ["root", "worker"])
        let matches = tree.rows(expanded: [], matching: { $0.displayName == "check" })
        precondition(matches.count == 1 && matches[0].depth == 0)
        let invalid = SessionTree(units: [root, unit("missing", parent: "gone"), unit("remote", parent: "host-b:root"), unit("self", parent: "self"), unit("cycle-a", parent: "cycle-b"), unit("cycle-b", parent: "cycle-a")], host: "host-a")
        precondition(invalid.rows(expanded: []).count == 6)
        let qualified = SessionTree(units: [root, unit("local", parent: "host-a:root")], host: "host-a")
        precondition(qualified.rows(expanded: []).count == 1)
        precondition(qualified.rows(expanded: ["host-a:root"]).count == 2)
        precondition(root.allowsComposition(takenOver: false))
        precondition(!agent.allowsComposition(takenOver: false))
        precondition(agent.allowsComposition(takenOver: true))
        precondition(!lane.allowsComposition(takenOver: true))
        precondition(!unit("completed", role: "lane", activity: "done").allowsComposition(takenOver: true))
        precondition(!unit("stopped", parent: "root", activity: "stopped").allowsComposition(takenOver: true))
        precondition(!unit("orphan", parent: "missing").allowsComposition(takenOver: false))
        var next = agent; next.session_id = "session-b"
        precondition(next.takeoverIdentity != agent.takeoverIdentity)
        next = agent; next.started = 100
        precondition(next.takeoverIdentity != agent.takeoverIdentity)
        var resultOnly = unit("result", role: "lane")
        resultOnly.result = .object(["status": .string("blocked")])
        precondition(resultOnly.isFinished && !resultOnly.allowsComposition(takenOver: true))
        let old = try JSONDecoder().decode(Unit.self, from: Data(#"{"name":"old","runtime":"example"}"#.utf8))
        precondition(!old.isCommand && !old.isProgrammatic)
        let notes: JSONValue = .object(["blocked": .array([.object(["question": .string("Need review"), "recommend": .string("Wait")])]),
                                             "assumed": .array([.string("Use current defaults")]), "denied": .array([.string("deploy")])])
        let exec: JSONValue = .object(["agent": .object(["last_message": .string("Finished work\nBLOCKED: Need review — recommend: Wait\nASSUMED(Keep API stable)"), "denied": .array([.string("deploy")])])])
        let lines = LaneResult.noteLines(notes, exec: exec)
        precondition(lines == ["BLOCKED: Need review — recommend: Wait", "ASSUMED(Use current defaults)", "Denied: deploy", "ASSUMED(Keep API stable)"])
        precondition(LaneResult.noteLines(nil, exec: nil).isEmpty)
        let linked: JSONValue = .object(["commits": .array([.object(["sha": .string("abc1234"), "url": .string("https://example.com/commit/abc1234")])]),
                                              "links": .array([.object(["url": .string("javascript:invalid")])]),
                                              "chips": .array([.object(["text": .string("PR #42"), "url": .string("https://example.com/pull/42")])])])
        precondition(LaneResult.links(linked).map(\.label) == ["abc1234", "PR #42"])
        let many = (0..<800).map { unit("worker-\($0)", parent: $0 < 100 ? nil : "worker-\($0 % 100)") }
        let expanded = Set((0..<100).map { "host-a:worker-\($0)" })
        let large = SessionTree(units: many, host: "host-a").rows(expanded: expanded)
        precondition(large.count == 800 && Set(large.map(\.unit.displayName)).count == 800)
        precondition(large.filter { $0.depth == 0 }.allSatisfy { $0.childCount == 7 })
        precondition(large.filter { $0.depth == 1 }.count == 700)
        var updated = many
        updated[400].activity = "idle"
        let changed = SessionTree(units: updated, host: "host-a").rows(expanded: expanded)
        precondition(large.map(\.unit.displayName) == changed.map(\.unit.displayName))
        print("Programmatic session checks passed")
    }
}
