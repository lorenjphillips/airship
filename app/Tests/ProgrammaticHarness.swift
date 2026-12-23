import Foundation

@main struct ProgrammaticHarness {
    static func ownedLanes() {
        func unit(_ name: String, _ role: String, owner: String, activity: String = "working", phase: String? = "live", id: String? = nil) -> Unit {
            Unit(name: name, role: role, activity: activity, owner: owner, phase: phase, unit_id: id ?? "u-" + name)
        }
        let home = [unit("planner", "orchestrator", owner: "operator"), unit("other", "orchestrator", owner: "u-planner"),
                    unit("build", "lane", owner: "u-planner"), unit("quiet", "lane", owner: "u-planner", activity: "stopped"),
                    unit("done", "lane", owner: "u-planner", activity: "done", phase: "stopped"),
                    unit("nested", "lane", owner: "u-done"), unit("mine", "lane", owner: "operator"),
                    unit("late", "lane", owner: "u-gone", activity: "failed", phase: "stopped")]
        let away = [unit("remote", "lane", owner: "host-a:u-planner"), unit("build", "lane", owner: "host-c:u-planner", id: "u-build-b"),
                    unit("ended", "lane", owner: "host-a:u-planner", activity: "stopped", phase: "stopped")]
        let hosts: [(String, HostStatus?)] = [
            ("host-a", HostStatus(units: home)),
            ("host-b", HostStatus(units: away))]
        let roll = LaneRoll(hosts)
        let tree = SessionTree(units: home, host: "host-a", roll: roll)
        let open: Set<String> = ["host-a:planner", tree.lanesKey]
        let rows = tree.rows(expanded: open)
        precondition(rows.map(\.key) == ["host-a:other", "host-a:planner", "host-a:build", "host-b:build", "host-a:nested", "host-a:quiet", "host-b:remote", "host-a:mine"])
        precondition(rows.map(\.depth) == [0, 0, 1, 1, 1, 1, 1, 1], "Live lanes nest under their owner; launched orchestrators stay top-level")
        precondition(tree.rows(expanded: [], matching: { ["done", "late"].contains($0.displayName) }).isEmpty, "Filtering never reveals finished lanes")
        let running = tree.orchestrators
        precondition(running.map(\.0.unit.displayName) == ["planner", "other"] && running.map(\.1) == [5, 0])
        let remote = SessionTree(units: away, host: "host-b", roll: roll)
        precondition(remote.isEmpty, "Finished lanes leave no trace on their host")
        var settled = unit("settled", "lane", owner: "u-planner", activity: "stopped", phase: "stopped")
        precondition(settled.isSettledLane)
        settled.move = MoveInfo(state: "active")
        precondition(!settled.isSettledLane, "A moving lane keeps its row")
        settled.move = nil
        settled.lane = .object(["status": .string("working")])
        precondition(!settled.isSettledLane, "A lane resuming after a service restart keeps its row")
    }
    static func heldLanes() {
        func lane(_ name: String, activity: String = "stopped", reason: String? = nil, owner: String = "u-planner", result: JSONValue? = nil) -> Unit {
            Unit(name: name, role: "lane", result: result, activity: activity, reason: reason, owner: owner, phase: "stopped", unit_id: "u-" + name)
        }
        let units = [Unit(name: "planner", role: "orchestrator", activity: "idle", unit_id: "u-planner"),
                     lane("dirty", reason: "Workspace /work/a was kept because it has uncommitted changes."),
                     lane("ahead", activity: "done", reason: "Workspace /work/b was kept because it has unpushed commits."),
                     lane("asks", activity: "done"), lane("answered", activity: "done"),
                     lane("unsure", activity: "done", result: .object(["blocked": .array([.object(["question": .string("Which port?")])])])),
                     lane("clean", activity: "done", result: .object(["blocked": .array([])])),
                     lane("broken", activity: "failed", reason: "Tests failed"),
                     lane("mine", reason: "Workspace was kept: git failed", owner: "operator")]
        let decisions = [Decision(asker: Asker(unit: "asks"), status: "open", question: "Merge it?"), Decision(asker: Asker(unit: "answered"), status: "answered", question: "Old")]
        let roll = LaneRoll([("host-a", HostStatus(units: units, decisions: decisions))])
        let tree = SessionTree(units: units, host: "host-a", roll: roll)
        let rows = tree.rows(expanded: ["host-a:planner", tree.lanesKey])
        precondition(rows.map(\.unit.displayName) == ["planner", "ahead", "asks", "dirty", "unsure", "mine"], "Only held lanes keep a row; failed lanes with nothing to lose do not")
        precondition(rows.map { $0.hold?.label } == [nil, "Unpushed commits", "Unanswered question", "Uncommitted changes", "Unanswered question", "Unsaved work"])
        precondition(rows[2].hold?.detail == "Merge it?" && rows[4].hold?.detail == "Which port?" && rows[3].hold?.detail.contains("/work/a") == true)
        precondition(rows[0].heldBelow == 0 && tree.rows(expanded: [])[0].heldBelow == 4 && tree.heldUnowned == 1, "A closed group still asks for attention")
        precondition(tree.orchestrators.map(\.1) == [0], "Held lanes are not running")
    }
    static func history() throws {
        func entry(_ id: String, _ role: String, closed: Double, owner: String? = nil, title: String? = nil) -> HistoryEntry {
            HistoryEntry(id: "h-" + id, name: id, role: role, unit_id: "u-" + id, owner: owner, owner_title: title, closed: closed)
        }
        let units = [("host-a", Unit(title: "Live planner", name: "live", role: "orchestrator", owner: "operator", unit_id: "u-live")),
                     ("host-a", Unit(name: "helper", role: "agent", owner: "u-live", unit_id: "u-helper"))]
        let records = [("host-a", entry("mine", "lane", closed: 99, owner: "operator")), ("host-a", entry("legacy", "lane", closed: 98)),
                       ("host-a", entry("old", "lane", closed: 10, owner: "u-live", title: "Earlier title")),
                       ("host-b", entry("far", "lane", closed: 50, owner: "host-a:u-live")), ("host-a", entry("nested", "lane", closed: 20, owner: "u-helper")),
                       ("host-a", entry("closed", "orchestrator", closed: 60, owner: "u-live")), ("host-a", entry("child", "lane", closed: 30, owner: "u-closed")),
                       ("host-b", entry("lost", "lane", closed: 40, owner: "host-c:u-gone", title: "Gone planner")), ("host-b", entry("bare", "lane", closed: 5, owner: "u-unknown"))]
        let groups = HistoryGroup.groups(records, units: units)
        precondition(groups.map(\.row.title) == ["closed", "Live planner", "Gone planner", "Closed orchestrator", "Started by you"], "Newest group first, yours last")
        precondition(groups.map { $0.rows.map(\.title) } == [["child"], ["far", "nested", "old"], ["lost"], ["bare"], ["mine", "legacy"]])
        precondition(groups[0].row.entry?.id == "h-closed" && groups[1].row.entry == nil && groups[1].row.host == "host-a", "A launched orchestrator stays top-level and keeps its own actions")
        precondition(groups.allSatisfy(\.row.isGroup) && Set(groups.flatMap { [$0.row] + $0.rows }.map(\.id)).count == 13)
        precondition(groups[1].filtered { $0.contains("far") }?.rows.map(\.title) == ["far"] && groups[1].filtered { $0.contains("Live planner") }?.rows.count == 3 && groups[1].filtered { _ in false } == nil)
        let decoded = try JSONDecoder().decode(HistoryEntry.self, from: Data(#"{"id":"h-1","name":"x","role":"lane","owner":"box-a:u-1","owner_title":"Planner"}"#.utf8))
        precondition(HistoryGroup.groups([("host-a", decoded)], units: []).map(\.row.title) == ["Planner"])
    }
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
        precondition(tree.parent(of: "host-a:check") == "host-a:worker")
        precondition(tree.rows(expanded: ["host-a:root"]).map(\.unit.displayName) == ["root", "worker"])
        let matches = tree.rows(expanded: [], matching: { $0.displayName == "check" })
        precondition(matches.map(\.unit.displayName) == ["root", "worker", "check"])
        precondition(matches.map(\.depth) == [0, 1, 2])
        let invalid = SessionTree(units: [root, unit("missing", parent: "gone"), unit("remote", parent: "host-b:root"), unit("self", parent: "self"), unit("cycle-a", parent: "cycle-b"), unit("cycle-b", parent: "cycle-a")], host: "host-a")
        precondition(invalid.rows(expanded: []).count == 6)
        let qualified = SessionTree(units: [root, unit("local", parent: "host-a:root")], host: "host-a")
        precondition(qualified.rows(expanded: []).count == 1)
        precondition(qualified.rows(expanded: ["host-a:root"]).count == 2)
        var identified = root
        identified.unit_id = "u-root"
        let owned = unit("owned", role: "lane", parent: "u-root")
        let remote = unit("remote", role: "lane", parent: "host-b:u-root")
        let orphan = unit("orphan", role: "lane")
        let missing = unit("missing", role: "lane", parent: "gone")
        let nestedRoot = unit("top", role: "orchestrator", parent: "root")
        let grouped = SessionTree(units: [orphan, remote, missing, owned, nestedRoot, identified], host: "host-a")
        precondition(grouped.parent(of: "host-a:owned") == "host-a:root")
        precondition(grouped.parent(of: "host-a:top") == nil)
        precondition(grouped.parent(of: "host-a:remote") == nil)
        precondition(grouped.isInLanesGroup("host-a:remote") && !grouped.isInLanesGroup("host-a:owned"))
        precondition(grouped.rows(expanded: []).map(\.unit.displayName) == ["root", "top"])
        let groupsOpen: Set<String> = ["host-a:root", grouped.lanesKey]
        let groupedRows = grouped.rows(expanded: groupsOpen)
        precondition(groupedRows.map(\.unit.displayName) == ["root", "owned", "top", "missing", "orphan", "remote"])
        precondition(groupedRows.map(\.depth) == [0, 1, 0, 1, 1, 1])
        precondition(groupedRows.filter(\.inLanesGroup).map(\.unit.displayName) == ["missing", "orphan", "remote"])
        precondition(grouped.rows(expanded: groupsOpen.subtracting([grouped.lanesKey])).count == 3)
        precondition(grouped.rows(expanded: groupsOpen).map(\.unit.displayName) == groupedRows.map(\.unit.displayName))
        let filtered = grouped.rows(expanded: [], matching: { $0.displayName == "remote" })
        precondition(filtered.count == 1 && filtered[0].inLanesGroup && filtered[0].depth == 1)
        let localID = SessionTree(units: [identified, unit("local-id", role: "lane", parent: "host-a:u-root")], host: "host-a")
        precondition(localID.parent(of: "host-a:local-id") == "host-a:root")
        let broken = SessionTree(units: [unit("self", role: "lane", parent: "self"),
                                        unit("cycle-a", role: "lane", parent: "cycle-b"),
                                        unit("cycle-b", role: "lane", parent: "cycle-a"),
                                        unit("standalone"), unit("child", role: "lane", parent: "standalone")], host: "host-a")
        precondition(broken.unownedLanes.count == 4)
        precondition(broken.rows(expanded: [broken.lanesKey]).count == 5)
        ownedLanes()
        heldLanes()
        try history()
        for activity in Activity.allCases {
            let orchestrator = SessionIndicator(role: "orchestrator", activity: activity)
            let lane = SessionIndicator(role: "lane", activity: activity)
            precondition(orchestrator.logo && !lane.logo)
            precondition(orchestrator.working == [.working, .starting, .refreshing].contains(activity))
            precondition(lane.pulses(reduceMotion: false) == (activity == .working))
            precondition(!lane.pulses(reduceMotion: true))
            precondition(orchestrator.label == "Orchestrator · " + activity.title)
            precondition(lane.label == "Lane · " + activity.title)
            let stale = SessionIndicator(role: "lane", activity: activity, stale: true)
            precondition(!stale.pulses(reduceMotion: false) && !stale.working)
            let staleOrchestrator = SessionIndicator(role: "orchestrator", activity: activity, stale: true)
            precondition(staleOrchestrator.logo && !staleOrchestrator.working)
        }
        func decoded(_ json: String) throws -> Unit { try JSONDecoder().decode(Unit.self, from: Data(json.utf8)) }
        let child = try decoded(#"{"name":"planner","role":"orchestrator","process_kind":"session","runtime":"example","parent":"box-a:u-root","activity":"working","caps":{"inbox":true,"oneshot":false}}"#)
        precondition(child.isTypeable && ComposerState(child, reachable: true) == .ready)
        let closedInbox = try decoded(#"{"name":"worker","role":"agent","runtime":"example","parent":"u-root","activity":"idle","caps":{"inbox":false,"oneshot":false}}"#)
        precondition(ComposerState(closedInbox, reachable: true) == .ready)
        let oneshot = try decoded(#"{"name":"build","role":"agent","runtime":"example","activity":"working","caps":{"oneshot":true}}"#)
        precondition(oneshot.isLane && ComposerState(oneshot, reachable: true) == .lane)
        for (kind, activity, state) in [("runner", "working", ComposerState.lane), ("runner", "done", .finished), ("session", "working", .ready), ("session", "idle", .ready),
                                        ("session", "done", .finished), ("session", "stopped", .finished), ("command", "working", .command)] {
            let started = try decoded(#"{"name":"build","role":"lane","process_kind":"\#(kind)","runtime":"example","activity":"\#(activity)","caps":{"oneshot":true}}"#)
            precondition(ComposerState(started, reachable: true) == state && started.isTypeable == (state == .ready), kind + " lane " + activity)
        }
        precondition(root.isTypeable && agent.isTypeable && unit("orphan", parent: "missing").isTypeable)
        precondition(ComposerState(unit("build", role: "lane"), reachable: true) == .lane)
        precondition(ComposerState(lane, reachable: true) == .command)
        let serviceCommand = try decoded(#"{"name":"server","role":"agent","process_kind":"command","runtime":null,"activity":"working","caps":{"oneshot":false}}"#)
        precondition(ComposerState(serviceCommand, reachable: true) == .command)
        precondition(ComposerState(unit("built", role: "lane", activity: "done"), reachable: true) == .finished)
        let stopped = unit("stopped", parent: "root", activity: "stopped")
        precondition(ComposerState(stopped, reachable: true) == .stopped)
        precondition(ComposerState(child, reachable: false) == .offline && ComposerState(nil, reachable: true) == .missing)
        precondition(ComposerState(child, reachable: false, connecting: true) == .connecting && ComposerState(nil, reachable: false, connecting: true) == .connecting)
        let moving = try decoded(#"{"name":"planner","role":"orchestrator","runtime":"example","activity":"stopped","caps":{"oneshot":false},"move":{"role":"source","state":"active","from":"box-a","to":"box-b"}}"#)
        precondition(moving.isTypeable && moving.move?.to == "box-b" && ComposerState(moving, reachable: true) == .moving)
        var settled = moving
        settled.move?.state = "rolled_back"
        precondition(ComposerState(settled, reachable: true) == .stopped)
        let expected: [(ComposerState, String, [ComposerAction])] = [
            (.lane, "Lane running. It works from its brief and can't receive messages.", [.messageOrchestrator, .openTerminal]),
            (.command, "Command running. There is no agent to message.", [.openTerminal]),
            (.finished, "Finished. This run can't receive messages.", [.messageOrchestrator, .openTerminal]),
            (.stopped, "Session stopped. Restart it to send a message.", [.restart, .openTerminal]),
            (.connecting, "Connecting to Box A. You can send when it connects.", [.openTerminal]),
            (.offline, "Can't reach Box A. Your draft is kept.", [.retry]),
            (.moving, "Moving to Box B. You can send when the move finishes.", [.openTerminal])]
        for (state, copy, actions) in expected {
            precondition(state.message(host: "Box A", destination: "Box B") == copy)
            precondition(state.actions(orchestrator: true) == actions)
            precondition(state.actions(orchestrator: false) == actions.filter { $0 != .messageOrchestrator })
        }
        precondition(ComposerState.ready.message(host: "Box A", destination: "Box B") == nil && ComposerState.ready.actions(orchestrator: true).isEmpty)
        precondition(ComposerState.missing.actions(orchestrator: false) == [.retry, .openTerminal])
        var resultOnly = unit("result", role: "lane")
        resultOnly.result = .object(["status": .string("blocked")])
        precondition(resultOnly.isFinished && ComposerState(resultOnly, reachable: true) == .finished)
        let old = try decoded(#"{"name":"old","runtime":"example"}"#)
        precondition(!old.isCommand && !old.isLane && old.isTypeable)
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
