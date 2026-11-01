import Foundation

@main
struct MoveHarness {
    static func main() throws {
        var count = 0
        func check(_ value: Bool, _ message: String) {
            precondition(value, message)
            count += 1
        }
        let pending = PendingMove(source: MoveSource(host: "box-a", name: "worker"), to: "box-b")
        let report = MoveReport(verdict: "ok", plan: MovePlan(session: MovePlan.Session(id: "exact-native-session")), checks: [])
        for when in ["idle", "now"] {
            for leave in [Set<String>(), Set(["file.y", "submodule.x"])] {
                for workspace in [Optional<String>.none, "~/new checkout;$(literal)", ""] {
                    for waits in [false, true] {
                        var state = MoveSheetState(pending: pending, when: when, leave: leave, workspace: workspace ?? "", customWorkspace: workspace != nil)
                        let request = state.request
                        let id = state.beginCheck()
                        let result = waits ? MoveReport(verdict: "wait", checks: [Check(level: "wait")]) : report
                        state.completeCheck(id, request: request, report: result)
                        let args = state.argv()
                        check(Array(args.prefix(6)) == ["move", "box-a:worker", "--to", "box-b", "--when", when], "Exact source and destination")
                        check(args.contains("--workspace") == (workspace != nil), "Workspace selection")
                        if let workspace { check(args[args.firstIndex(of: "--workspace")! + 1] == workspace, "Literal destination path") }
                        check(args.contains("--leave") == !leave.isEmpty, "Leave selection")
                        check(args.contains("--after-blockers") == waits, "Wait selection")
                        check(state.checked && state.canMove && args.last == "--detach", "Matching preflight permits move")
                        check(request.arguments(check: true) == ["move", "check"] + Array(request.arguments(check: false).dropFirst()), "Check and move use identical choices")
                        if !waits { check(state.report?.plan?.session?.id == "exact-native-session", "Native session identity is retained") }
                    }
                }
            }
        }
        let changes: [(inout MoveSheetState) -> Void] = [
            { $0.pending.to = "box-c" },
            { $0.customWorkspace = true; $0.workspace = "~/new" },
            { $0.when = "now" },
            { $0.leave = ["file.x"] },
            { $0.pending.source.name = "different" }
        ]
        for change in changes {
            var state = MoveSheetState(pending: pending)
            let original = state.request
            let first = state.beginCheck()
            state.completeCheck(first, request: original, report: report)
            check(state.checked, "First preflight accepted")
            change(&state)
            check(!state.checked && !state.accepts(first, request: original), "Changed request rejects stale completion synchronously")
            state.invalidate()
            check(state.report == nil && !state.checked, "Choices clear old report")
            let current = state.request
            let second = state.beginCheck()
            state.completeCheck(first, request: original, report: report)
            check(state.report == nil, "Late old report cannot repopulate checks")
            state.completeCheck(second, request: current, report: report)
            check(state.checked, "Current request accepted")
            let third = state.beginCheck()
            check(state.report == nil && !state.checked, "Recheck clears prior success")
            state.completeCheck(second, request: current, report: report)
            check(state.report == nil, "Same request with an older generation is rejected")
            state.completeCheck(third, request: current, report: nil)
            check(!state.checked && !state.canMove, "Failed recheck cannot reuse success")
        }
        var state = MoveSheetState(pending: pending)
        state.report = MoveReport(verdict: "fail", checks: [Check(id: "dest.path", level: "fail", leavable: false)])
        state.leave = ["dest.path"]
        check(!state.canMove, "Destination safety failure cannot be left behind")
        check(MoveSource.decode(pending.source.payload) == pending.source, "Move payload round trip")
        let captured = MoveSource(host: "box-a", name: "worker", unitID: "immutable-original")
        check(MoveSource.decode(captured.payload) == captured, "Captured immutable Move payload round trip")
        check(captured.target == "box-a:immutable-original" && captured.name == "worker", "Move selector remains separate from its label")
        let raw = MoveSource(host: "box-a", name: "%42")
        check(MoveSource.decode(raw.payload) == raw && raw.target == "box-a:%42", "Raw pane payload remains compatible")
        check(MoveSource.decode("airship-move\tbox-a\tworker\t") == nil, "Empty explicit owner is rejected")
        check(MoveSource.decode("airship-move\thost\tname\textra") == nil, "Legacy payload cannot acquire an unversioned owner")
        var capturedState = MoveSheetState(pending: PendingMove(source: captured, to: "box-b"))
        let capturedRequest = capturedState.request
        let capturedID = capturedState.beginCheck()
        capturedState.pending.source.unitID = "immutable-replacement"
        capturedState.completeCheck(capturedID, request: capturedRequest, report: report)
        check(!capturedState.checked && capturedState.report == nil, "Same-label owner replacement rejects an old preflight")
        let originalMove = try JSONDecoder().decode(MoveRecord.self, from: Data(#"{"id":"move-original","unit":"box-a:reused-name","unit_id":"original-immutable-unit","from":"box-a","to":"box-b","state":"rolled_back"}"#.utf8))
        let recovered = PendingMove.recovery(originalMove)!
        check(recovered.source.name == "reused-name" && recovered.source.unitID == "original-immutable-unit", "Historical recovery captures the public immutable source independently of the current name owner")
        let recoveryRequest = MoveSheetState(pending: recovered).request
        check(recoveryRequest.arguments(check: true)[2] == "box-a:original-immutable-unit" && recoveryRequest.arguments(check: false)[1] == "box-a:original-immutable-unit", "Historical preflight and dispatch keep the original immutable source")
        check(PendingMove.recovery(originalMove, to: "box-c")?.source == recovered.source, "Another Host retains the same historical source")
        check(PendingMove.recovery(originalMove, to: "box-a") == nil, "Historical retry refuses its own source host")
        let legacyMove = try JSONDecoder().decode(MoveRecord.self, from: Data(#"{"id":"legacy-move","unit":"reused-name","from":"box-a","to":"box-b","state":"rolled_back"}"#.utf8))
        check(legacyMove.unit_id == nil && MoveSource.recovery(legacyMove) == nil && PendingMove.recovery(legacyMove) == nil, "Legacy moves without immutable ownership remain inspectable without inferring a current name owner")
        var invalidMove = originalMove; invalidMove.unit_id = ""
        check(PendingMove.recovery(invalidMove) == nil, "Empty historical owner cannot become a name selector")
        invalidMove = originalMove; invalidMove.state = "frozen"
        check(PendingMove.recovery(invalidMove) == nil, "Frozen moves retain their existing move-resume recovery")
        print("Move checks passed: \(count)")
    }
}
