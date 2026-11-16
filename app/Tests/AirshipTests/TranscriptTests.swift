import XCTest
@testable import Airship

final class TranscriptTests: XCTestCase {
    func testContractFramesReplacementAndReset() throws {
        let event = #"{"schema":"airship/v1","event":{"type":"transcript","unit":"planner","host":"studio","data":{"id":"call","kind":"tool","tool":{"name":"Read","input":{},"category":"read","status":"running"}}}}"#
        guard case .event(let parsed) = TranscriptParser.parse(Data(event.utf8)) else { return XCTFail("event frame") }
        XCTAssertEqual(parsed.id, "call")
        XCTAssertEqual(parsed.tool?.status, "running")
        let reset = #"{"schema":"airship/v1","event":{"type":"transcript_reset","data":{"session_id":"next"}}}"#
        guard case .reset(let id) = TranscriptParser.parse(Data(reset.utf8)) else { return XCTFail("reset frame") }
        XCTAssertEqual(id?.session_id, "next")
        guard case .failure(let failure) = TranscriptParser.parse(Data("{not json}".utf8)) else { return XCTFail("Lost records must require resync") }
        XCTAssertEqual(failure.error?.details?["resync"]?.bool, true)
        XCTAssertNotNil(failure.error?.hint)
        let history = ChatHistory()
        history.apply([parsed]); let before = history.preparations
        history.apply([parsed]); XCTAssertEqual(history.preparations, before)
        var done = parsed; done.tool?.status = "ok"; history.apply([done])
        XCTAssertEqual(history.items.count, 1)
        XCTAssertEqual(history.preparations, before + 1)
    }

    func testFiveThousandEventFixtureHasBoundedPreparationAndIncrementalAppend() throws {
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let data = try Data(contentsOf: root.appendingPathComponent("Fixtures/transcript-5000.json"))
        let page = try XCTUnwrap(JSONDecoder().decode(Envelope.self, from: data).data(as: TranscriptPage.self))
        let history = ChatHistory()
        history.replace(page)
        XCTAssertEqual(history.items.count, ChatHistory.limit)
        XCTAssertEqual(history.preparations, ChatHistory.limit, "off-window markdown is never prepared")
        let count = history.preparations
        let first = history.items[0].id
        let unchanged = try XCTUnwrap(history.items.last?.event)
        history.apply([unchanged])
        XCTAssertEqual(history.preparations, count)
        history.apply([TranscriptEvent(id: "appended", kind: "assistant", text: "New **message**")])
        XCTAssertEqual(history.preparations, count + 1, "append must not prepare existing messages again")
        XCTAssertEqual(history.items.count, ChatHistory.limit + 1, "appending never replaces the window")
        XCTAssertEqual(history.items.last?.id, "appended")
        XCTAssertEqual(history.items.first?.id, first)
    }

    @MainActor func testClosingChatEndsFollowerAndLeavesNoPipeSpin() async throws {
        let dir = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent("airship-transcript-test-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship"), pid = dir.appendingPathComponent("pid"), calls = dir.appendingPathComponent("calls")
        let event = #"{"schema":"airship/v1","event":{"type":"transcript","data":{"id":"first","kind":"assistant","text":"Hello"}}}"#
        let body = "#!/bin/sh\nprintf '%s' $$ > " + Shell.q(pid.path) + "\nprintf '%s\\n' \"$AIRSHIP_CLIENT $*\" >> " + Shell.q(calls.path) + "\nprintf '%s\\n' " + Shell.q(event) + "\nwhile IFS= read -r line; do :; done\n"
        try body.write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        let received = expectation(description: "event")
        let stream = Transcript(path: script.path, target: TermTarget(host: "studio", target: "planner", title: "planner")) { lines in
            if lines.contains(where: { if case .event = $0 { return true }; return false }) { received.fulfill() }
        }
        stream.start(); stream.start()
        await fulfillment(of: [received], timeout: 3)
        let processID = try XCTUnwrap(Int32(String(contentsOf: pid, encoding: .utf8)))
        stream.stop()
        try await Task.sleep(nanoseconds: 1_300_000_000)
        XCTAssertEqual(kill(processID, 0), -1, "closing chat must end its process")
        let invocations = try String(contentsOf: calls, encoding: .utf8).split(separator: "\n")
        XCTAssertEqual(invocations.count, 1)
        XCTAssertEqual(invocations.first, "app transcript planner --tail 200 --follow --host studio --json")
        func cpu() -> Double { var usage = rusage(); getrusage(RUSAGE_SELF, &usage); return Double(usage.ru_utime.tv_sec + usage.ru_stime.tv_sec) + Double(usage.ru_utime.tv_usec + usage.ru_stime.tv_usec) / 1e6 }
        let before = cpu(); try await Task.sleep(nanoseconds: 500_000_000)
        XCTAssertLessThan(cpu() - before, 0.2)
    }

    func testBrowsingHoldsLiveEventsUntilFollowAndNeverDropsThem() {
        let history = ChatHistory()
        history.apply([TranscriptEvent(id: "one", kind: "assistant", text: "First")])
        history.browse()
        history.apply([TranscriptEvent(id: "two", kind: "assistant", text: "Second")])
        history.apply([TranscriptEvent(id: "two", kind: "assistant", text: "Second, finished")])
        XCTAssertEqual(history.pending, 1)
        XCTAssertEqual(history.items.map(\.id), ["one"])
        history.apply([TranscriptEvent(id: "one", kind: "assistant", text: "First, edited")])
        XCTAssertEqual(history.items.first?.event.text, "First, edited", "shown rows still update in place")
        history.apply([TranscriptEvent(id: "zero", kind: "user", text: "Earlier")], earlier: true)
        XCTAssertEqual(history.items.map(\.id), ["zero", "one"])
        history.follow()
        XCTAssertFalse(history.browsing)
        XCTAssertEqual(history.pending, 0)
        XCTAssertEqual(history.items.map(\.id), ["zero", "one", "two"])
        XCTAssertEqual(history.items.last?.event.text, "Second, finished")
        history.reset(); XCTAssertTrue(history.items.isEmpty)
    }
    func testWindowIsAppendOnlyAndTrimsFromTheTopWithAUsableCursor() {
        let history = ChatHistory()
        let events = (0..<ChatHistory.limit).map { TranscriptEvent(id: "event-\($0)", kind: "assistant", text: "Message \($0)") }
        history.replace(TranscriptPage(session_id: "session", events: events, before: "scope:42:event-0", cursor: "scope:42:event-399"))
        let first = history.items[0]
        for index in 0..<ChatHistory.slack {
            history.apply([TranscriptEvent(id: "live-\(index)", kind: "assistant", text: "Live \(index)")])
        }
        XCTAssertEqual(history.items.count, ChatHistory.limit + ChatHistory.slack)
        XCTAssertEqual(history.items.first, first, "rows keep their identity while the window grows")
        XCTAssertEqual(history.before, "scope:42:event-0")
        history.apply([TranscriptEvent(id: "live-overflow", kind: "assistant", text: "Overflow")])
        XCTAssertEqual(history.items.count, ChatHistory.limit)
        XCTAssertEqual(history.items.last?.id, "live-overflow")
        XCTAssertEqual(history.items.first?.id, "event-101")
        XCTAssertEqual(history.before, "scope:42:event-101", "paging back resumes exactly where the window was trimmed")
        let unknown = ChatHistory()
        unknown.replace(TranscriptPage(session_id: "session", events: events))
        for index in 0...ChatHistory.slack { unknown.apply([TranscriptEvent(id: "live-\(index)", kind: "assistant", text: "Live")]) }
        XCTAssertEqual(unknown.items.count, ChatHistory.limit + ChatHistory.slack + 1, "no trim without a cursor to page back with")
    }
    func testRereadEventsWithNewBindingFieldsDoNotInvalidateRows() {
        let history = ChatHistory()
        history.apply([TranscriptEvent(id: "one", kind: "assistant", text: "Same **text**")])
        let revision = history.revision, prepared = history.preparations
        var again = TranscriptEvent(id: "one", kind: "assistant", text: "Same **text**")
        again.unit_id = "unit"; again.launch_id = "launch"; again.conversation_revision = 3; again.session_id = "session"
        history.apply([again])
        XCTAssertEqual(history.revision, revision)
        XCTAssertEqual(history.preparations, prepared)
        history.toggle("one"); XCTAssertTrue(history.expanded.contains("one"))
        history.replace(TranscriptPage(session_id: "session", events: [again]))
        XCTAssertEqual(history.preparations, prepared)
        XCTAssertTrue(history.expanded.contains("one"), "expansion survives a refresh of the same row")
        history.toggle("one"); XCTAssertFalse(history.expanded.contains("one"))
    }
    func testSameBatchToolResultWinsAndTailRefreshReusesPreparedRows() {
        let history = ChatHistory()
        var call = TranscriptEvent(id: "call", kind: "tool", tool: TranscriptTool(status: "running"))
        var done = call; done.tool?.status = "ok"
        history.apply([call, done])
        XCTAssertEqual(history.items.count, 1)
        XCTAssertEqual(history.items.first?.event.tool?.status, "ok")
        XCTAssertEqual(history.preparations, 1)
        let revision = history.revision
        history.apply([done]); XCTAssertEqual(history.revision, revision)
        history.replace(TranscriptPage(session_id: "same", events: [done], before: "earlier"))
        XCTAssertEqual(history.preparations, 1, "refresh must reuse unchanged prepared markdown")
        call.id = "new"; history.apply([call]); XCTAssertEqual(history.preparations, 2)
    }

    @MainActor func testMockChatDoesNotFollowAndUnavailableTranscriptStaysInChat() async {
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let cli = MockCLI(fixtures: root.appendingPathComponent("Fixtures"))
        cli.useTranscriptFixture("transcript-empty")
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: cli)
        store.openTerminal("studio", "planner")
        let target = store.terminal!
        store.terminalModes[target.id] = false
        await store.chat.open(target, store: store)
        XCTAssertFalse(store.showsTerminal(target))
        XCTAssertNotNil(store.chat.unavailable)
        XCTAssertFalse(cli.calls.contains { $0.contains("--follow") })
        store.terminalModes[target.id] = false
        let fresh = SessionLaunch(CreateState(host: "studio")); fresh.target = target
        store.sessions[target.id] = fresh
        await store.chat.open(target, store: store)
        XCTAssertEqual(store.terminalModes[target.id], false, "a fresh idle session keeps its composer")
        XCTAssertTrue(store.chat.history.items.isEmpty)
        XCTAssertNotNil(store.chat.unavailable)
        fresh.markSubmitted(); fresh.pendingText = "First message"
        await store.chat.open(target, store: store)
        XCTAssertNotNil(store.chat.unavailable, "Missing first transcript is explicit and does not hide the composer")
        XCTAssertFalse(store.chat.ended)
        await store.chat.open(target, store: store)
        XCTAssertNotNil(store.chat.unavailable, "Expired first-message grace uses explicit recovery")
        let count = cli.calls.count
        store.visibility(false)
        await store.chat.open(target, store: store)
        XCTAssertEqual(cli.calls.count, count, "hidden windows do not read transcripts")
        store.shutdown()
    }

    func testUnavailableReasonsAndEmptyTranscript() {
        for reason in ["session_unknown", "transcript_missing", "runtime_unsupported", "future_reason"] {
            XCTAssertNotNil(TranscriptPage(reason: reason).unavailableMessage)
        }
        XCTAssertNil(TranscriptPage(session_id: "known", events: []).unavailableMessage)
        XCTAssertNotNil(TranscriptPage(events: []).unavailableMessage)
    }

    func testOpaqueTranscriptCursorsCannotBecomeGlobalOptions() {
        let args = CLIArgs.full(["transcript", "planner", "--before", "--host"], host: "studio")
        XCTAssertEqual(args, ["transcript", "planner", "--before=--host", "--host", "studio", "--json"])
    }

    func testGeneratedFollowFixtureMatchesParser() throws {
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let data = try Data(contentsOf: root.appendingPathComponent("Fixtures/transcript.jsonl"))
        let lines = data.split(separator: 10).compactMap { TranscriptParser.parse(Data($0)) }
        XCTAssertEqual(lines.count, 9)
        guard let last = lines.last, case .reset(let session) = last else { return XCTFail("last frame resets the transcript") }
        XCTAssertEqual(session?.session_id, "synthetic-next")
    }

    @MainActor func testImmediateEOFRetainsFinalResetBeforeEnded() async throws {
        let dir = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent("airship-transcript-eof-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship")
        let line = #"{"schema":"airship/v1","event":{"type":"transcript_reset","data":{"session_id":"next"}}}"#
        try ("#!/bin/sh\nprintf '%s\\n' " + Shell.q(line) + "\n").write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        let ended = expectation(description: "EOF")
        var order: [String] = []
        let stream = Transcript(path: script.path, target: TermTarget(host: "studio", target: "planner", title: "planner")) { lines in
            for line in lines {
                if case .reset = line { order.append("reset") }
                if case .ended = line { order.append("ended"); ended.fulfill() }
            }
        }
        defer { stream.stop() }
        stream.start()
        await fulfillment(of: [ended], timeout: 3)
        XCTAssertEqual(order, ["reset", "ended"])
    }

    func testInitialTailEnvelopeIsDeliveredAsPage() {
        let line = #"{"schema":"airship/v1","ok":true,"data":{"session_id":"session","events":[],"before":"older","cursor":"tail"}}"#
        guard case .page(let page) = TranscriptParser.parse(Data(line.utf8)) else { return XCTFail("initial page") }
        XCTAssertEqual(page.session_id, "session")
        XCTAssertEqual(page.before, "older")
    }

}
