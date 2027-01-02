import Foundation
import Observation
import SwiftUI

final class PreparationHeartbeat: @unchecked Sendable {
    let started = DispatchSemaphore(value: 0)
    let heartbeat = DispatchSemaphore(value: 0)
    private let lock = NSLock()
    private var responsive = false
    var observedHeartbeat: Bool { lock.withLock { responsive } }
    func prepare(_ events: [TranscriptEvent]) -> [TranscriptEvent] {
        if events.count > 1 {
            started.signal()
            let received = heartbeat.wait(timeout: .now() + 2) == .success
            lock.withLock { responsive = received }
        }
        return ChatPreparation.shared.prepare(events)
    }
}
@main struct TranscriptHarness {
    @MainActor static func payloadBudgets() {
        let mib = 1_048_576
        func tool(_ id: String, bytes: Int) -> TranscriptEvent {
            let result = TranscriptTool.Result(text: String(repeating: "x", count: bytes - id.utf8.count - 4))
            return TranscriptEvent(id: id, kind: "tool", tool: TranscriptTool(result: result))
        }
        func history(_ bytes: Int) -> ChatHistory {
            let history = ChatHistory()
            history.replace(TranscriptPage(session_id: "chat", events: [tool("active", bytes: bytes)], before: "opaque"))
            precondition(history.byteCount == bytes)
            return history
        }
        let browsing = history(9 * mib)
        browsing.browse()
        browsing.apply([tool("a", bytes: 2 * mib), tool("b", bytes: 2 * mib)])
        precondition(browsing.pending == 2 && browsing.deferredBytes == 4 * mib && !browsing.needsLatest)
        browsing.apply([tool("b", bytes: mib)])
        precondition(browsing.pending == 2 && browsing.deferredBytes == 3 * mib)
        browsing.apply([tool("b", bytes: 3 * mib)])
        precondition(browsing.pending == 1 && browsing.deferredBytes == 3 * mib && browsing.needsLatest)
        browsing.follow()
        precondition(browsing.browsing && browsing.items.count == 1 && browsing.earlierArguments == ["--before", "opaque"])
        precondition(browsing.byteCount == 12 * mib)

        var cache = InactiveChatCache()
        cache.retain(history(4 * mib), for: "old")
        cache.retain(browsing, for: "reading")
        let full = cache.byteCount
        precondition(full == 16 * mib)
        cache.retain(history(mib), for: "new")
        precondition(cache.take("old") == nil && cache.byteCount == 13 * mib)
        let oversized = history(17 * mib)
        cache.retain(oversized, for: "huge")
        precondition(cache.take("huge") == nil && cache.byteCount == 13 * mib)
        precondition(oversized.items.first?.event.tool?.result?.text?.utf8.count == 17 * mib - 10)
        print("Inactive payload bytes before and after eviction", full, cache.byteCount, "including deferred", browsing.deferredBytes)
        precondition(cache.take("reading") === browsing && cache.byteCount == mib)
        browsing.resume()
        browsing.reconcile(TranscriptPage(session_id: "chat", events: [tool("latest", bytes: 5 * mib)]))
        precondition(!browsing.browsing && !browsing.needsLatest && browsing.deferredBytes == 0)
        precondition(browsing.items.first?.id == "latest" && browsing.byteCount == 5 * mib)
        browsing.browse()
        browsing.apply([tool("huge", bytes: 5 * mib)])
        precondition(browsing.pending == 0 && browsing.needsLatest && browsing.deferredBytes == 0)
        browsing.apply([tool("small", bytes: mib)])
        browsing.reset()
        precondition(browsing.byteCount == 0 && !browsing.needsLatest)
        browsing.browse()
        browsing.apply([tool("small", bytes: mib)])
        browsing.follow()
        precondition(browsing.byteCount == mib && browsing.deferredBytes == 0 && browsing.items.count == 1)

        let prepared = ChatPreparation()
        let first = String(repeating: "a", count: mib)
        let second = String(repeating: "b", count: mib)
        let large = String(repeating: "c", count: 2 * mib + 1)
        func message(_ id: String, _ text: String) -> TranscriptEvent { TranscriptEvent(id: id, text: text) }
        let page = prepared.prepare([message("a", first), message("b", second), message("c", large), message("d", first)])
        let peak = prepared.byteCount
        precondition(peak == 4 * mib && page[0].prepared === page[3].prepared)
        let other = prepared.prepare([message("a", "é"), message("b", second)])
        precondition(prepared.byteCount == 2 * mib + 4)
        print("Prepared payload bytes before and after eviction", peak, prepared.byteCount)
        let active = ChatHistory()
        active.replace(TranscriptPage(events: other))
        precondition(active.items[0].markdown === other[0].prepared)
        active.reconcile(TranscriptPage(events: page))
        for (item, event) in zip(active.items, page) {
            precondition(item.markdown === event.prepared && item.event.prepared == nil)
            precondition(item.document.blocks == [.paragraph(event.text!)])
            precondition(item.payloadBytes == 1 + 2 * event.text!.utf8.count)
        }
        let pressure = prepared.prepare([message("x", first), message("y", second), message("z", "third"), message("w", first)])
        precondition(pressure[0].prepared === pressure[3].prepared && prepared.byteCount <= ChatPreparation.byteLimit)
        active.browse()
        active.reconcile(TranscriptPage(events: [page[3], pressure[0]]))
        active.follow()
        precondition(active.items.last?.markdown === pressure[0].prepared)
        active.browse()
        active.apply(prepared.prepare([message("pending", first)]))
        precondition(active.deferredBytes == 7 + 2 * mib)
        active.apply([message("pending", "new")])
        precondition(active.deferredBytes == 10)
        var oversizedEvent = page[2]
        oversizedEvent.id = "oversize"
        active.apply([oversizedEvent])
        precondition(active.needsLatest && active.deferredBytes == 0)
        let diff = ChatItem(TranscriptEvent(id: "d", tool: TranscriptTool(result: .init(diff: "é\nx"))))
        precondition(diff.payloadBytes == 8)
        diff.update(TranscriptEvent(id: "d", text: "ok", tool: TranscriptTool(result: .init(diff: "a"))))
        precondition(diff.payloadBytes == 7)
    }

    @MainActor static func emptyReplacement() {
        let history = ChatHistory()
        let rows = (1...40).map { TranscriptEvent(id: "old-\($0)", kind: "assistant", text: "Reply") }
        history.replace(TranscriptPage(session_id: "session", events: rows, before: "old-cursor"))
        history.apply([])
        history.reconcile(TranscriptPage(session_id: "session", events: [], reason: "transcript_missing"))
        history.reconcile(TranscriptPage(session_id: "session"))
        precondition(history.items.map(\.id) == rows.map(\.id) && history.before == "old-cursor")

        history.reconcile(TranscriptPage(session_id: "session", events: []))
        precondition(history.items.isEmpty && history.before == nil && history.session == "session")
        history.apply([TranscriptEvent(id: "next", kind: "user", text: "Next turn")])
        precondition(history.items.map(\.id) == ["next"])
    }

    @MainActor static func toolPaging() throws {
        let rows = (1...20).map { TranscriptEvent(id: "row-\($0)", kind: "user") }
        let tail = TranscriptPage(session_id: "session", events: rows, before: "before")
        let running = TranscriptEvent(id: "call", kind: "tool", tool: TranscriptTool(status: "running"))
        let wire = #"{"id":"call","kind":"tool","update_only":true,"tool":{"status":"ok","result":{"text":"done"}}}"#
        let update = try JSONDecoder().decode(TranscriptEvent.self, from: Data(wire.utf8))
        var completed = update
        completed.update_only = nil
        let history = ChatHistory()
        for browsing in [false, true] {
            history.replace(tail)
            if browsing { history.browse() }
            history.apply([update])
            precondition(history.items.map(\.event) == rows && history.pending == 0)
            history.follow()
            history.prepend(TranscriptPage(events: [running], before: "older"))
            precondition(history.items.map(\.event) == [completed] + rows)
            precondition(history.deferredBytes == 0 && history.before == "older")
        }
        history.replace(tail)
        history.apply([completed])
        let original = history.items.last
        history.prepend(TranscriptPage(events: [completed]))
        precondition(history.items.first === original && history.items.map(\.event) == [completed] + rows)
        history.replace(tail)
        history.browse()
        history.apply([running])
        history.apply([update])
        precondition(history.pending == 1)
        history.follow()
        precondition(history.items.map(\.event) == rows + [completed])
        history.replace(tail)
        history.apply([running, update])
        precondition(history.items.map(\.event) == rows + [completed])
        history.replace(TranscriptPage(events: [running] + rows))
        let first = history.items.first
        history.apply([update])
        precondition(history.items.first === first && history.items.map(\.event) == [completed] + rows)
    }

    @MainActor static func browsingReconnect() {
        func rows(_ range: ClosedRange<Int>) -> [TranscriptEvent] {
            range.map { TranscriptEvent(id: "row-\($0)", kind: "assistant", text: "Reply \($0)") }
        }
        let original = TranscriptPage(session_id: "session", events: rows(1...20), before: "before-original")
        let tail = TranscriptPage(session_id: "session", events: rows(22...41), before: "before-tail")
        let history = ChatHistory()
        history.replace(original)
        history.browse()
        history.scrollAnchor = "row-8"
        history.reconcile(tail)
        history.apply(rows(42...42))
        history.follow()
        precondition(history.needsLatest && history.browsing && history.scrollAnchor == "row-8")
        precondition(history.items.map(\.id) == rows(1...20).map(\.id) && history.before == "before-original")
        history.resume()
        history.reconcile(TranscriptPage(session_id: "session", events: rows(23...42), before: "before-fresh"))
        precondition(!history.needsLatest && !history.browsing && history.pending == 0)
        precondition(history.earlierArguments == ["--before", "before-fresh"])
        history.browse()
        history.prepend(TranscriptPage(session_id: "session", events: rows(1...22), before: "before-original"))
        precondition(history.items.map(\.id) == rows(1...42).map(\.id))

        history.replace(original)
        history.browse()
        history.reconcile(TranscriptPage(session_id: "session", events: rows(20...39)))
        precondition(!history.needsLatest && history.pending == 19)
        history.reconcile(tail)
        precondition(!history.needsLatest && history.pending == 21)
        history.follow()
        precondition(history.items.map(\.id) == rows(1...41).map(\.id) && history.before == "before-original")

        history.browse()
        history.reconcile(TranscriptPage(session_id: "session", events: rows(39...39) + rows(41...43)))
        precondition(history.needsLatest, "Shared IDs alone cannot prove an ordered overlap")

        history.replace(original)
        history.browse()
        history.scrollAnchor = "row-8"
        history.reconcile(TranscriptPage(session_id: "session", events: []))
        history.apply(rows(42...42))
        history.follow()
        precondition(history.needsLatest && history.items.map(\.id) == rows(1...20).map(\.id))
        history.resume()
        history.reconcile(TranscriptPage(session_id: "session", events: []))
        history.follow()
        precondition(history.items.isEmpty && history.pending == 0 && !history.needsLatest)
        precondition(history.scrollAnchor == nil && history.before == nil)
    }

    @MainActor static func opaqueCursors() async throws {
        func events(_ prefix: String, _ count: Int) -> [TranscriptEvent] { (0..<count).map { TranscriptEvent(id: "\(prefix)-\($0)", kind: "assistant", text: "Row \($0)") } }
        let history = ChatHistory()
        history.replace(TranscriptPage(session_id: "session", events: events("tail", 200), before: "t1.scope.1000", cursor: "t1.scope.9000.9000"))
        precondition(history.before == "t1.scope.1000" && history.session == "session")
        for event in events("live", 5000) {
            history.apply([event])
            precondition(history.items.count <= ChatHistory.limit + ChatHistory.slack)
        }
        precondition(history.canPage && history.recoveryAnchor != nil, "a missing page token cannot prevent bounded retention")
        precondition(history.earlierArguments == ["--around", history.items.first!.id], "recover paging from the retained event, never invent a cursor")
        let top = history.items.suffix(400).first!.id
        history.anchor(TranscriptPage(session_id: "session", events: history.items.suffix(400).map(\.event), before: "t1.scope.5000"))
        precondition(history.items.count == 400 && history.items.first?.id == top && history.before == "t1.scope.5000")
        precondition(history.recoveryAnchor == nil && history.earlierArguments == ["--before", "t1.scope.5000"])
        history.browse()
        history.scrollAnchor = top
        for index in 0..<50 {
            let older = TranscriptPage(session_id: "session", events: events("older-\(index)", 100), before: "t1.scope.\(index)")
            history.prepend(older)
            precondition(history.items.count <= 500 && history.items.first?.id == "older-\(index)-0")
            precondition(history.before == older.before && history.recoveryAnchor == nil)
        }
        precondition(history.needsLatest, "paging evicts the distant tail and requires a fresh latest page")
        let browsed = history.items.map(\.id)
        for event in events("waiting", 1000) { history.apply([event]) }
        precondition(history.pending == 400 && history.items.map(\.id) == browsed)
        history.follow()
        precondition(history.browsing, "automatic bottom tracking must not splice a noncontiguous tail onto older history")
        history.resume()
        history.reconcile(TranscriptPage(session_id: "session", events: events("latest", 200), before: "t1.scope.latest"))
        precondition(!history.needsLatest && !history.browsing && history.pending == 0 && history.items.first?.id == "latest-0")
        history.browse()
        history.prepend(TranscriptPage(session_id: "session", events: events("start", 100)))
        precondition(!history.canPage, "reaching the beginning clears the earlier control")
        history.apply(events("batch", 1000))
        precondition(history.needsLatest && history.pending == 400, "a single overflowing batch also requires a fresh tail")
        let bounded = ChatHistory()
        bounded.replace(TranscriptPage(session_id: "session", events: events("base", 400)))
        bounded.learn(TranscriptPage(events: Array(bounded.items.dropFirst().map(\.event)), before: "t1.scope.near-start"))
        bounded.toggle("base-0")
        bounded.apply(events("burst", 400))
        precondition(bounded.items.count <= 500 && bounded.expanded.isEmpty && bounded.gaps.count == bounded.items.count,
                     "an insufficient known boundary cannot defeat the hard cap or retain evicted row metadata")
        precondition(bounded.recoveryAnchor == bounded.items.first?.id)
        let retained = bounded.items[0]
        bounded.browse()
        bounded.prepend(TranscriptPage(events: events("recovered", 50) + bounded.items.prefix(51).map(\.event), before: "t1.scope.recovered"))
        precondition(bounded.items[50] === retained && bounded.items.first?.id == "recovered-0")
        precondition(Set(bounded.items.map(\.id)).count == bounded.items.count && bounded.recoveryAnchor == nil)
        precondition(bounded.earlierArguments == ["--before", "t1.scope.recovered"], "overlapping around pages resume ordinary opaque-token paging")
        let epoch = history.epoch
        history.reset()
        precondition(history.epoch != epoch && history.session == nil && history.before == nil && !history.wantsAnchor)
        print("Bounded transcript windows recover opaque cursors and reload evicted tails.")
    }

    @MainActor static func rowInvalidation() {
        let history = ChatHistory()
        history.apply([TranscriptEvent(id: "stream", kind: "assistant", text: "Before"), TranscriptEvent(id: "stable", kind: "user", text: "Unchanged")])
        let identities = history.items.map(ObjectIdentifier.init)
        let changed = DispatchSemaphore(value: 0)
        withObservationTracking { _ = history.gaps } onChange: { preconditionFailure("a text delta invalidated cached spacing") }
        withObservationTracking { _ = history.items } onChange: { preconditionFailure("a delta republished the row collection") }
        withObservationTracking { _ = history.items.map(\.kind) } onChange: { preconditionFailure("a text delta invalidated row spacing") }
        withObservationTracking { _ = history.items[1].event } onChange: { preconditionFailure("a delta invalidated another row") }
        withObservationTracking { _ = history.items[0].event } onChange: { changed.signal() }
        history.apply([TranscriptEvent(id: "stream", kind: "assistant", text: "After **streaming**")])
        precondition(changed.wait(timeout: .now()) == .success)
        precondition(history.items.map(ObjectIdentifier.init) == identities)
        precondition(history.items[0].event.text == "After **streaming**")
        precondition(history.gaps["stream"] == 24 && history.gaps["stable"] == 20)
        let rhythm = ChatHistory()
        rhythm.apply([TranscriptEvent(id: "a", kind: "tool"), TranscriptEvent(id: "b", kind: "thinking")])
        precondition(rhythm.gaps["a"] == 6 && rhythm.gaps["b"] == 12)
        rhythm.apply([TranscriptEvent(id: "b", kind: "user")])
        precondition(rhythm.gaps["a"] == 24 && rhythm.gaps["b"] == 20)
        rhythm.reset()
        precondition(rhythm.gaps.isEmpty)
        print("Transcript deltas invalidate only their persistent row; spacing follows kind changes")
    }

    static func incrementalMarkdown() {
        let sparse = String(repeating: "x|", count: 16) + "\n" + String(repeating: "---|", count: 16)
            + String(repeating: "\n|", count: 32)
        precondition(MarkdownDocument.parse(sparse).blocks == [.source(sparse)])
        let samples = [
            "Intro **bold** 🛫\n\n# Heading\n\n```swift\nlet x = 1\n\nlet y = 2\n```\n\nAfter",
            "Before\n\n| A | B |\n| --- | --- |\n| 1 | `a|b` |\n| 2 | end |\n\nAfter",
            "Start\n\n- one\n\n  continuation\n  - nested\n- two\n\nAfter",
            "> quote\n>\n> paragraph\n\nAfter\n\n---\nend",
            "Heading\r\n\r\ntext\r\nnext",
            "A | B\n--- | ---\nx | y",
            "# Earlier\n\nIntro\n" + sparse + "\nAfter",
            "# Settled\n\nIntro 雪\nA | B\n--- | --- | ---\nnext",
            "Before\n\n> A | B\n> --- | ---\n> x | y",
            "Start\n\nEarlier\n\nA | B\r\n- | -\r\nx | y\r\nafter"
        ]
        for sample in samples {
            var previous = "", document = MarkdownDocument.parse("")
            for character in sample {
                let text = previous + String(character)
                document = document.updating(from: previous, to: text)
                precondition(document == MarkdownDocument.parse(text), "incremental markdown changed structure at \(text)")
                previous = text
            }
            precondition(document.updating(from: previous, to: "Replacement") == MarkdownDocument.parse("Replacement"))
        }
        let prefix = String(repeating: "Completed paragraph with **bold** and `code`.\n\n", count: 300)
        let initial = MarkdownDocument.parse(prefix + "tail")
        let before = Date()
        for index in 0..<100 { _ = MarkdownDocument.parse(prefix + "tail \(index)") }
        let full = Date().timeIntervalSince(before)
        let after = Date()
        for index in 0..<100 { _ = initial.updating(from: prefix + "tail", to: prefix + "tail \(index)") }
        print("Markdown 300 settled blocks: full \(full * 10) ms/update; incremental \(Date().timeIntervalSince(after) * 10) ms/update")
    }

    @MainActor static func toolArguments() throws {
        let short = Array(repeating: "x", count: 24).joined(separator: "\n")
        precondition(!ToolDetail.needsScroll(short))
        precondition(ToolDetail.needsScroll(short + "\nx"))
        precondition(ToolDetail.needsScroll(short + "\n"))
        precondition(ToolDetail.needsScroll(String(repeating: "x", count: 1500)))
        let decoder = JSONDecoder()
        let raw = #"{"id":"a","kind":"tool","tool":{"name":"Grep","title":"src","input":{"pattern":"needle","path":"src","flags":[true,null,3]},"status":"ok","result":{"text":"none"}}}"#
        let event = try decoder.decode(TranscriptEvent.self, from: Data(raw.utf8))
        guard let input = event.tool?.input else { preconditionFailure("Missing arguments") }
        precondition(input.label == "Arguments" && input.text.contains("needle"))
        let encoded = try JSONEncoder().encode(event)
        let original = try decoder.decode(JSONValue.self, from: Data(raw.utf8))
        let copy = try decoder.decode(JSONValue.self, from: encoded)
        precondition(original["tool"] == copy["tool"])
        let integers = #"{"ids":[9007199254740993,-9007199254740993,18446744073709551615]}"#
        let exact = try decoder.decode(TranscriptTool.Input.self, from: Data(integers.utf8))
        precondition(exact.text == integers)
        let reencoded = try JSONEncoder().encode(exact)
        precondition(String(decoding: reencoded, as: UTF8.self) == integers)
        var stripped = event
        stripped.tool?.input = nil
        let history = ChatHistory()
        history.replace(TranscriptPage(session_id: "chat", events: [stripped]))
        let bytes = history.byteCount
        history.apply([event])
        precondition(history.items.count == 1 && history.byteCount == bytes + input.text.utf8.count)

        var interrupted = event
        interrupted.tool?.status = "interrupted"
        history.apply([interrupted])
        precondition(history.items.first?.event.tool?.statusLabel(live: true) == "Interrupted")
        interrupted.tool?.status = "unconfirmed"
        history.apply([interrupted])
        precondition(history.items.first?.failed == true && history.items.first?.event.tool?.statusLabel(live: true) == "Unconfirmed")
        history.apply([event])
        precondition(history.items.count == 1 && history.items.first?.event.tool?.statusLabel(live: true) == "Done")

        let preview = try decoder.decode(TranscriptTool.self, from: Data(#"{"input":{"preview":"partial"}}"#.utf8))
        precondition(preview.input?.label == "Arguments (preview)" && preview.input?.text == "partial")
        let large = try JSONEncoder().encode(["input": ["cmd": String(repeating: "界", count: 4000)]])
        let bounded = try decoder.decode(TranscriptTool.self, from: large)
        guard let capped = bounded.input else { preconditionFailure("Missing preview") }
        precondition(capped.preview && (7998...8000).contains(capped.text.utf8.count) && !capped.text.contains("�"))
        let roundTrip = try decoder.decode(TranscriptTool.self, from: JSONEncoder().encode(bounded))
        precondition(roundTrip == bounded)
    }

    @MainActor static func main() async throws {
        try toolArguments()
        let recovery = StreamRecovery()
        func retry(reset: Bool = false, settled: Bool = false) -> Bool {
            recovery.began(reset: reset)
            if settled { recovery.receivedPage(at: .now - .seconds(StreamRecovery.settled)) }
            defer { recovery.cancel() }
            return recovery.schedule { preconditionFailure("Cancelled retry ran") }
        }
        for _ in StreamRecovery.delays { precondition(retry()) }
        precondition(!retry(), "Unsuccessful starts must exhaust the retry budget")
        precondition(retry(settled: true), "A stable page restores retries")
        for _ in StreamRecovery.delays.dropFirst() { precondition(retry()) }
        precondition(!retry() && retry(reset: true), "Explicit retry or projection change gets a fresh budget")
        payloadBudgets()
        incrementalMarkdown()
        rowInvalidation()
        let rows = (0..<5000).map { #"{"id":"message-\#($0)","ts":-1,"kind":"\#($0 % 2 == 0 ? "user" : "assistant")","text":"A bounded conversation with `inline code`.","truncated":false}"# }
        let data = Data((#"{"schema":"airship/v1","ok":true,"command":"transcript","host":"studio","data":{"session_id":"synthetic-large","events":["# + rows.joined(separator: ",") + "]}}").utf8)
        let start = Date()
        let page = try JSONDecoder().decode(Envelope.self, from: data).data(as: TranscriptPage.self)!
        let decoded = Date()
        let cursorArgs = CLIArgs.full(["transcript", "planner", "--before", "--host"], host: "studio")
        precondition(cursorArgs.contains("--before=--host"))
        let history = ChatHistory(); history.replace(page)
        let prepared = Date()
        precondition(history.items.count == 400 && history.preparations == 400)
        let prior = history.preparations
        history.apply([history.items.last!.event]); precondition(history.preparations == prior)
        let appendStart = Date()
        for i in 0..<100 { history.apply([TranscriptEvent(id: "append-\(i)", kind: "assistant", text: "New **message** with `code`.")]) }
        precondition(history.items.count <= 500 && history.items.last?.id == "append-99" && history.preparations == prior + 100)
        print(String(format: "5000 events: decode %.2f ms, prepare retained 400 %.2f ms, 100 appends %.2f ms; preparations %d", decoded.timeIntervalSince(start) * 1000, prepared.timeIntervalSince(decoded) * 1000, Date().timeIntervalSince(appendStart) * 1000, history.preparations))
        let dir = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent("airship-chat-harness-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        ChatScrollHarness.run()
        await ChatScrollHarness.historyReads()
        emptyReplacement()
        browsingReconnect()
        try toolPaging()
        try await opaqueCursors()
        let script = dir.appendingPathComponent("airship"), pidFile = dir.appendingPathComponent("pid")
        let body = """
        #!/bin/sh
        trap '' TERM
        printf '%s' $$ > \(Shell.q(pidFile.path))
        printf '%s\\n' '{"schema":"airship/v1","event":{"type":"transcript","data":{"id":"one","kind":"assistant","text":"Hello"}}}'
        while kill -0 \(getpid()) 2>/dev/null; do /bin/sleep 0.1; done
        """
        try body.write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        let firstEvent = FixtureEvent()
        var gotEvent = false
        let stream = Transcript(path: script.path, target: TermTarget(host: "studio", target: "planner", title: "planner")) { lines in
            for line in lines {
                if case .event(let event) = line {
                    gotEvent = event.id == "one" && event.text == "Hello"
                    firstEvent.signal()
                }
            }
        }
        let launched = ContinuousClock.now
        stream.start(); stream.start()
        let first = await firstEvent.wait("first transcript event")
        print("Transcript event in \(launched.duration(to: first))")
        precondition(gotEvent)
        let pid = Int32(try String(contentsOf: pidFile, encoding: .utf8))!
        let shutdownBudget = Duration.milliseconds(1100)
        func checkExit(_ pid: Int32, from start: ContinuousClock.Instant, _ stage: String) async throws {
            let exited = try await FixtureEvent.waitUntil { kill(pid, 0) == -1 && errno == ESRCH }
            let elapsed = start.duration(to: .now)
            precondition(exited, "\(stage) follower \(pid) still alive after \(elapsed)")
            precondition(elapsed <= shutdownBudget, "\(stage) follower \(pid) exited after \(elapsed), budget \(shutdownBudget)")
            print("\(stage) follower exit in \(elapsed)")
        }
        func stop(_ follower: Transcript, _ pid: Int32, _ stage: String) async throws {
            let start = ContinuousClock.now
            follower.stop()
            try await checkExit(pid, from: start, stage)
        }
        try await stop(stream, pid, "Forced")
        func cpu() -> Double { var u = rusage(); getrusage(RUSAGE_SELF, &u); return Double(u.ru_utime.tv_sec + u.ru_stime.tv_sec) + Double(u.ru_utime.tv_usec + u.ru_stime.tv_usec) / 1e6 }
        let before = cpu(); try await Task.sleep(nanoseconds: 500_000_000)
        let idle = cpu() - before
        precondition(idle < 0.2, "A stopped follower must leave the app idle over a half-second sample")
        let instant = dir.appendingPathComponent("instant")
        try "#!/bin/sh\nprintf '%s\\n' '{\"schema\":\"airship/v1\",\"event\":{\"type\":\"transcript_reset\",\"data\":{\"session_id\":\"next\"}}}'\n".write(to: instant, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: instant.path)
        for _ in 0..<8 {
            let ended = FixtureEvent()
            var frames: [String] = []
            let eof = Transcript(path: instant.path, target: TermTarget(host: "studio", target: "planner", title: "planner")) { lines in
                for line in lines { if case .reset = line { frames.append("reset") }; if case .ended = line { frames.append("ended"); ended.signal() } }
            }
            eof.start()
            await ended.wait("EOF after reset")
            precondition(frames == ["reset", "ended"], "EOF lost or reordered the final frame")
            eof.stop()
        }
        let owned = dir.appendingPathComponent("owned"), ownedCalls = dir.appendingPathComponent("owned-calls")
        let bigEvents = (0..<200).map { i in JSONValue.object(["id": .string("large-\(i)"), "kind": .string("assistant"), "text": .string(String(repeating: "x", count: 8192))]) }
        let pageFile = dir.appendingPathComponent("large-page")
        let pageEnvelope = Envelope.success(.object(["session_id": .string("session"), "events": .array(bigEvents), "cursor": .string("tail")]))
        var pageBytes = try JSONEncoder().encode(pageEnvelope); pageBytes.append(10)
        try pageBytes.write(to: pageFile)
        let eventLine = #"{"schema":"airship/v1","event":{"type":"transcript","data":{"id":"live","kind":"assistant","text":"Live"}}}"#
        let ownedBody = "#!/bin/sh\nprintf '%s %s\\n' \"$$\" \"$*\" >> " + Shell.q(ownedCalls.path) + "\n/bin/cat " + Shell.q(pageFile.path) + "\nprintf '%s\\n' " + Shell.q(eventLine) + "\nwhile IFS= read -r line; do :; done\n"
        try ownedBody.write(to: owned, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: owned.path)
        let live = FixtureEvent()
        var gotPage = false, gotLive = false
        let owner = Transcript(path: owned.path, target: TermTarget(host: "studio", target: "planner", title: "planner"), loadTail: true) { lines in
            for line in lines {
                if case .page(let page) = line { gotPage = page.events?.count == 200 && page.events?.first?.text?.count == 8192 }
                if case .event = line { gotLive = gotPage; live.signal() }
            }
        }
        owner.start()
        await live.wait("live event after large page")
        precondition(gotPage && gotLive, "follower did not deliver its page before live events")
        let calls = try String(contentsOf: ownedCalls, encoding: .utf8).split(separator: "\n")
        precondition(calls.count == 1 && calls[0].contains("--tail 200 --follow"), "one process owns the page and the live tail")
        let livePID = Int32(calls[0].split(separator: " ")[0])!
        precondition(kill(livePID, 0) == 0, "follower ended after its page")
        var identified = TranscriptEvent(id: "same", kind: "assistant", text: "Same"); identified.session_id = "session"; identified.launch_id = "launch"
        precondition(identified == TranscriptEvent(id: "same", kind: "assistant", text: "Same"), "per-read identity must not redraw an unchanged row")
        try await stop(owner, livePID, "Live")
        let loading = dir.appendingPathComponent("loading"), loadingPID = dir.appendingPathComponent("loading-pid")
        try ("#!/bin/sh\nprintf '%s' $$ > " + Shell.q(loadingPID.path) + "\nwhile IFS= read -r line; do :; done\n").write(to: loading, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: loading.path)
        let pending = Transcript(path: loading.path, target: TermTarget(host: "studio", target: "planner", title: "planner"), loadTail: true) { _ in }
        try FixtureMarker(path: loadingPID).waitWhileStallingMainActor { pending.start() }
        let pendingPID = Int32(try String(contentsOf: loadingPID, encoding: .utf8))!
        try await stop(pending, pendingPID, "Loading")
        for (path, expected) in [(loading.path, "timeout"), (dir.appendingPathComponent("absent").path, "internal")] {
            let ended = FixtureEvent()
            var outcomes: [String] = []
            let attempt = Transcript(path: path, target: TermTarget(host: "studio", target: "planner", title: "planner"),
                                     loadTail: true, initialTimeout: .milliseconds(100)) { lines in
                for line in lines {
                    switch line {
                    case .failure(let error): outcomes.append(error.code ?? "unknown")
                    case .ended: outcomes.append("ended"); ended.signal()
                    default: outcomes.append("unexpected")
                    }
                }
            }
            attempt.start()
            await ended.wait("startup failure \(expected)")
            precondition(outcomes == [expected, "ended"], "Failed startup must release the follower for reconnect: \(outcomes)")
            attempt.stop()
        }
        let burst = dir.appendingPathComponent("burst"), burstPID = dir.appendingPathComponent("burst-pid")
        let burstBody = "#!/bin/sh\nprintf '%s' $$ > " + Shell.q(burstPID.path) + "\ni=0\nwhile [ $i -lt 4000 ]; do printf '%s\\n' " + Shell.q(eventLine) + "; i=$((i+1)); done\nwhile IFS= read -r line; do :; done\n"
        try burstBody.write(to: burst, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: burst.path)
        let reset = FixtureEvent()
        var overflow = false, largestBatch = 0, burstFailures = 0
        let bounded = Transcript(path: burst.path, target: TermTarget(host: "studio", target: "planner", title: "planner")) { lines in
            largestBatch = max(largestBatch, lines.count)
            for line in lines { if case .reset(let page) = line, page == nil { overflow = true; reset.signal() }; if case .failure = line { burstFailures += 1 } }
        }
        try FixtureMarker(path: burstPID).waitWhileStallingMainActor { bounded.start() }
        func occupyMainActor() { Thread.sleep(forTimeInterval: 0.5) }
        occupyMainActor()
        await reset.wait("burst overflow reset")
        precondition(overflow && burstFailures == 0 && largestBatch <= ChatDeliveryLimit.events, "A burst past the delivery limit must ask for one page refetch instead of failing the chat or building an unbounded backlog")
        let burstProcess = Int32(try String(contentsOf: burstPID, encoding: .utf8))!
        try await stop(bounded, burstProcess, "Overflow")
        let costly = dir.appendingPathComponent("costly"), costlyPID = dir.appendingPathComponent("costly-pid")
        let costlyPage = dir.appendingPathComponent("costly-page")
        let markdown = String(repeating: "- **Prepared** `code` and [a link](https://example.invalid).\n", count: 60)
        let costlyEvents = (0..<200).map { index in
            JSONValue.object(["id": .string("costly-\(index)"), "kind": .string("assistant"), "text": .string("Page \(index)\n\n" + markdown)])
        }
        var costlyBytes = try JSONEncoder().encode(Envelope.success(.object(["session_id": .string("session"), "events": .array(costlyEvents)])))
        costlyBytes.append(10)
        precondition(costlyBytes.count < 1_048_576)
        try costlyBytes.write(to: costlyPage)
        let costlyBody = "#!/bin/sh\nprintf '%s' $$ > " + Shell.q(costlyPID.path) + "\nprintf '%s\\n' " + Shell.q(eventLine) + "\n/bin/sleep 0.1\n/bin/cat " + Shell.q(costlyPage.path) + "\nwhile IFS= read -r line; do :; done\n"
        try costlyBody.write(to: costly, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: costly.path)
        let probe = PreparationHeartbeat()
        let pageReceived = FixtureEvent()
        var costlyFrames: [String] = []
        let preparing = Transcript(path: costly.path, target: TermTarget(host: "studio", target: "planner", title: "planner"), prepare: { probe.prepare($0) }) { lines in
            for line in lines {
                if case .event(let event) = line { costlyFrames.append(event.id) }
                if case .page(let page) = line {
                    let received = ChatHistory()
                    received.replace(page)
                    precondition(received.items.first?.markdown === page.events?.first?.prepared)
                    costlyFrames.append("page-\(page.events?.count ?? 0)")
                    pageReceived.signal()
                }
            }
        }
        preparing.start()
        func waitForPreparation() -> Bool { probe.started.wait(timeout: .now() + 15) == .success }
        let preparationStarted = waitForPreparation()
        var heartbeatRan = false
        let heartbeatStart = Date()
        var heartbeatDelay = 0.0
        DispatchQueue.main.async {
            MainActor.assumeIsolated {
                heartbeatDelay = Date().timeIntervalSince(heartbeatStart)
                heartbeatRan = true
                probe.heartbeat.signal()
            }
        }
        await pageReceived.wait("prepared page")
        let costlyProcess = Int32(try String(contentsOf: costlyPID, encoding: .utf8))!
        try await stop(preparing, costlyProcess, "Prepared")
        precondition(preparationStarted && heartbeatRan && probe.observedHeartbeat, "Main actor waited behind transcript preparation")
        precondition(costlyFrames == ["live", "page-200"], "Preparation reordered or duplicated delivery")
        print(String(format: "Main-actor heartbeat during held costly preparation: %.2f ms; ordered 200-event page delivered", heartbeatDelay * 1000))
        var lossFailures = 0
        func lossCheck(_ condition: Bool, _ message: String) {
            FileHandle.standardOutput.write(Data("\(condition ? "PASS" : "FAIL") \(message)\n".utf8))
            if !condition { lossFailures += 1 }
        }
        let invalidFrames = [
            #"{"schema":"airship/v999","event":{"type":"transcript","data":{"id":"wrong-version"}}}"#,
            #"{"schema":"airship/v1","event":{"type":"transcript","data":{"kind":"assistant","text":"Lost"}}}"#,
            #"{"schema":"airship/v1","event":{"type":"transcript_reset","data":{"events":"invalid"}}}"#,
            #"{"schema":"airship/v1","ok":true,"data":{"events":[{"text":"Missing identity"}]}}"#,
            #"{"schema":"airship/v1","event":false}"#,
            #"{"schema":"airship/v1","event":{"data":{"id":"lost","text":"Lost"}}}"#,
            #"{"schema":"airship/v1","event":{"type":"","data":{"id":"lost"}}}"#,
            #"{}"#,
            #"{"schema":"airship/v1","ok":true,"data":{"events":[{"id":"","text":"Lost"},{"id":"","text":"Collapsed"}]}}"#,
            #"{"schema":"airship/v1","event":{"type":"transcript_reset","data":{"session_id":"original","events":[{"id":""}]}}}"#,
            #"{"schema":7,"event":{"type":"transcript","data":{"id":"lost"}}}"#,
            #"{"schema":"airship/v1","event":{"type":"transcript","data":{"id":"lost","text":false}}}"#,
            #"{"schema":"airship/v1","event":{"type":"transcript","data":{"id":"lost","tool":{"result":{"text":false}}}}}"#
        ]
        for (index, frame) in invalidFrames.enumerated() {
            if case .failure(let error) = TranscriptParser.parse(Data(frame.utf8)) {
                lossCheck(error.error?.details?["resync"]?.bool == true, "Invalid known frame \(index) requires visible resync")
            } else { lossCheck(false, "Invalid known frame \(index) cannot disappear") }
        }
        let optional = #"{"schema":"airship/v1","event":{"type":"future_optional","data":{"new":true}}}"#
        lossCheck(TranscriptParser.parse(Data(optional.utf8)) == nil, "Unknown optional event stays forward compatible")
        let extended = #"{"schema":"airship/v1","event":{"type":"transcript","data":{"id":"extended","kind":"future_kind","text":"  Exact\n\ttext  ","future":true}}}"#
        if case .event(let event) = TranscriptParser.parse(Data(extended.utf8)) {
            lossCheck(event.id == "extended" && event.text == "  Exact\n\ttext  ", "Unknown fields and kinds preserve ordinary text")
        } else { lossCheck(false, "Valid extended event remains readable") }
        if case .event(let event) = TranscriptParser.parse(Data(#"{"event":{"type":"transcript","data":{"id":"legacy"}}}"#.utf8)) {
            lossCheck(event.id == "legacy", "Missing optional schema and event fields remain compatible")
        } else { lossCheck(false, "Legacy event remains readable") }
        let oversized = String(repeating: "x", count: 1_048_577)
        let lossCases = invalidFrames.map { (Data(($0 + "\n").utf8), false) }
            + [(Data((oversized + "\n").utf8), false), (Data(oversized.utf8), false), (Data((invalidFrames[3] + "\n").utf8), true)]
        let partialIndex = invalidFrames.count + 1
        for (index, item) in lossCases.enumerated() {
            let executable = dir.appendingPathComponent("loss-\(index)"), payload = dir.appendingPathComponent("loss-data-\(index)"), calls = dir.appendingPathComponent("loss-pid-\(index)")
            var bytes = Data((eventLine + "\n" + optional + "\n").utf8)
            bytes.append(item.0)
            if index != partialIndex { bytes.append(Data((eventLine.replacingOccurrences(of: "live", with: "after-loss") + "\n").utf8)) }
            try bytes.write(to: payload)
            let later = index == partialIndex ? "\n/bin/sleep 0.1\nprintf '%s\\n' '' " + Shell.q(eventLine.replacingOccurrences(of: "live", with: "after-loss")) : ""
            let script = "#!/bin/sh\nprintf '%s\\n' $$ >> " + Shell.q(calls.path) + "\n/bin/cat " + Shell.q(payload.path) + later + "\nwhile IFS= read -r line; do :; done\n"
            try script.write(to: executable, atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)
            let ended = FixtureEvent()
            var failures = 0, endings = 0, afterLoss = false, resync = false
            let reader = Transcript(path: executable.path, target: TermTarget(host: "box-a", target: "synthetic", title: "Synthetic"), loadTail: item.1) { lines in
                for line in lines {
                    if case .failure(let error) = line { failures += 1; resync = error.error?.details?["resync"]?.bool == true }
                    if case .ended = line { endings += 1; ended.signal() }
                    if case .event(let event) = line, event.id == "after-loss" { afterLoss = true }
                }
            }
            reader.start()
            let loss = await ended.wait("stream loss \(index)")
            lossCheck(failures == 1 && endings == 1 && resync && !afterLoss, "Stream loss \(index) stops once with visible resync and no later event")
            let pids = try String(contentsOf: calls, encoding: .utf8).split(separator: "\n").compactMap { Int32($0) }
            lossCheck(pids.count == 1, "Stream loss \(index) has one owned follower")
            for pid in pids { try await checkExit(pid, from: loss, "Stream loss \(index)") }
            reader.stop()
        }
        if lossFailures != 0 { throw NSError(domain: "TranscriptLoss", code: lossFailures) }
        print("One follower delivered a 1.6 MB page and then live events; close during initial load also ends its process.")
        print("Eight immediate-exit streams retained their final reset before EOF.")
        print(String(format: "Follower close: process ended; idle CPU %.4f s / 0.5 s; transcript regressions passed", idle))
    }
}
