import Foundation
import Observation

@main struct RenderStateHarness {
    @MainActor static func main() async throws {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1"], feedsEnabled: false)
        defer { store.shutdown() }
        var units = (0..<12).map { Unit(name: "cached-\($0)", runtime: "codex", activity: "idle", session_id: "session-\($0)", unit_id: "unit-\($0)", launch_id: "launch-0", conversation_revision: 0) }
        store.frames["box-a"] = HostStatus(id: "box-a", units: units)
        store.openTerminal("box-a", "cached-0")
        let first = store.chat.history
        first.replace(TranscriptPage(session_id: "session-0", events: [TranscriptEvent(id: "first", kind: "assistant", text: "Cached first conversation")]))
        first.reconcile(TranscriptPage(session_id: "session-0", events: [], reason: "transcript_missing"))
        precondition(first.items.first?.id == "first", "unavailable transcript erased known rows")
        first.toggle("first"); first.browse(); first.scrollAnchor = "first"
        store.openTerminal("box-a", "cached-1")
        precondition(store.chat.history.items.isEmpty, "new thread inherited another thread's rows")
        store.chat.history.apply([TranscriptEvent(id: "second", kind: "assistant", text: "Second conversation")])
        withObservationTracking { _ = store.terminal } onChange: {
            MainActor.assumeIsolated {
                precondition(store.chat.history === first, "selection was published before cached history activated")
            }
        }
        store.openTerminal("box-a", "cached-0")
        precondition(store.chat.history === first && first.expanded.contains("first") && first.scrollAnchor == "first" && first.browsing, "warm switch lost prepared rows or viewport state")
        units[0].launch_id = "launch-1"; units[0].session_id = "session-rebound"
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: units), ts: nil))
        precondition(store.chat.history === first, "session rebinding blanked known conversation")
        first.reconcile(TranscriptPage(session_id: "session-rebound", events: first.items.map(\.event)))
        precondition(first.browsing && first.scrollAnchor == "first" && first.expanded.contains("first"), "rebound page lost a valid anchor or disclosure")
        units[0].conversation_revision = 1
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: units), ts: nil))
        precondition(store.chat.history.items.isEmpty, "new conversation revision inherited old rows")
        for index in 1..<12 {
            store.openTerminal("box-a", "cached-\(index)")
            store.chat.history.apply([TranscriptEvent(id: "event-\(index)", kind: "assistant", text: "Cached")])
        }
        store.openTerminal("box-a", "cached-1")
        precondition(store.chat.history.items.isEmpty, "history LRU did not evict oldest entry")
        var unit = units[0]
        unit.activity = "working"; unit.since = Date().timeIntervalSince1970 - 4
        let presentation = ActivityPresentation(unit)
        let start = presentation.turnStart
        for _ in 0..<3 {
            unit.activity = "unknown"; presentation.update(unit)
            precondition(presentation.value == "working" && presentation.turnStart == start)
            try await Task.sleep(for: .milliseconds(50))
            unit.activity = "working"; presentation.update(unit)
        }
        unit.activity = "idle"; presentation.update(unit)
        precondition(presentation.value == "idle" && presentation.turnStart == nil)
        unit.activity = "unknown"; presentation.update(unit)
        try await Task.sleep(for: .milliseconds(1100))
        precondition(presentation.value == "unknown", "unknown activity never expired")
        unit.activity = "needs_you"; presentation.update(unit)
        precondition(presentation.value == "needs_you")
        print("Render state checks passed: warm switch, rebind, disclosure, conversation isolation, LRU, transient activity and expiry")
    }
}
