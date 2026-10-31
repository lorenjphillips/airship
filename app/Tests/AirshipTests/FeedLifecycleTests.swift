import XCTest
@testable import Airship

final class FeedLifecycleTests: XCTestCase {
    @MainActor func testOneWatchProcessRefreshAndHashDiff() async throws {
        let dir = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent("airship-feed-test-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship")
        let calls = dir.appendingPathComponent("calls")
        let output = #"{"schema":"airship/v1","event":{"type":"host","host":"box-a","data":{"id":"box-a","reachable":true}}}"#
        let body = "#!/bin/sh\nprintf '%s\\n' \"$*\" >> " + Shell.q(calls.path) + "\nprintf '%s\\n' " + Shell.q(output) + "\nwhile IFS= read -r line; do printf '%s\\n' " + Shell.q(output) + "; done\n"
        try body.write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        let frame = expectation(description: "frame"), beat = expectation(description: "deduplicated refresh")
        var hosts = 0
        let feed = Feed(path: script.path, fixtures: nil, onLine: { line in
            switch line {
            case .host: hosts += 1; frame.fulfill()
            case .beat: beat.fulfill()
            default: break
            }
        }, onState: { _ in })
        defer { feed.stop() }
        feed.start(interval: 5)
        await fulfillment(of: [frame], timeout: 3)
        feed.refresh()
        await fulfillment(of: [beat], timeout: 3)
        XCTAssertEqual(hosts, 1)
        let invocations = try String(contentsOf: calls, encoding: .utf8).split(separator: "\n")
        XCTAssertEqual(invocations.count, 1)
        XCTAssertEqual(invocations.first, "status --host all --watch --interval 5 --json")
    }
    @MainActor func testFeedReconnectsWithBackoffAndRetainsStaleState() async throws {
        let dir = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent("airship-feed-test-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship")
        let starts = dir.appendingPathComponent("starts")
        let body = "#!/bin/sh\nif [ ! -f " + Shell.q(starts.path) + " ]; then /usr/bin/touch " + Shell.q(starts.path) + "; exit 1; fi\nprintf '%s\\n' '{\"schema\":\"airship/v1\",\"event\":{\"type\":\"host_beat\",\"host\":\"box-a\"}}'\nwhile IFS= read -r line; do :; done\n"
        try body.write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        let down = expectation(description: "down"), recovered = expectation(description: "reconnected")
        let feed = Feed(path: script.path, fixtures: nil, onLine: { line in if case .beat = line { recovered.fulfill() } }, onState: { up in if !up { down.fulfill() } })
        defer { feed.stop() }
        let start = Date(); feed.start(interval: 5)
        await fulfillment(of: [down, recovered], timeout: 4)
        XCTAssertGreaterThanOrEqual(Date().timeIntervalSince(start), 0.9)
    }

    /// Restarts and stops must detach the old pipe: a handler left on a dead pipe fires forever and pins a core.
    @MainActor func testRestartsLeaveNoSpinningPipeMonitors() async throws {
        let dir = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent("airship-feed-test-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship")
        let output = #"{"schema":"airship/v1","event":{"type":"host","host":"box-a","data":{"id":"box-a","reachable":true}}}"#
        let body = "#!/bin/sh\nprintf '%s\\n' " + Shell.q(output) + "\nwhile IFS= read -r line; do :; done\n"
        try body.write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        var frame: XCTestExpectation? = expectation(description: "first frame")
        let feed = Feed(path: script.path, fixtures: nil, onLine: { line in
            switch line { case .host, .beat: frame?.fulfill(); frame = nil; default: break }   // repeats dedupe to beats
        }, onState: { _ in })
        feed.start(interval: 5)
        await fulfillment(of: [frame!], timeout: 3)
        for i in 0..<6 {
            let next = expectation(description: "frame after restart \(i)")
            frame = next
            feed.restart()
            await fulfillment(of: [next], timeout: 3)
        }
        feed.stop()
        try await Task.sleep(nanoseconds: 300_000_000)
        func cpuSeconds() -> Double {
            var u = rusage(); getrusage(RUSAGE_SELF, &u)
            return Double(u.ru_utime.tv_sec + u.ru_stime.tv_sec) + Double(u.ru_utime.tv_usec + u.ru_stime.tv_usec) / 1e6
        }
        let before = cpuSeconds()
        try await Task.sleep(nanoseconds: 1_000_000_000)
        XCTAssertLessThan(cpuSeconds() - before, 0.25, "an idle feed must not burn CPU after restarts")
    }
}
