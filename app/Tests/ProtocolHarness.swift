import Foundation

// Runs the actual protocol/process sources without an XCTest installation.
@main struct ProtocolHarness {
    static func main() async throws {
        let decoder = JSONDecoder()
        let host = try decoder.decode(HostStatus.self, from: Data(#"{"id":"box-a","units":[null,7,{"name":"worker","ctx_limit":"bad"}],"permissions":{"mode":"unattended"}}"#.utf8))
        precondition(host.units?.count == 1 && host.units?.first?.name == "worker")
        precondition(host.units?.first?.ctx_limit == nil && host.permissions?.mode == "unattended")
        _ = try decoder.decode(HostStatus.self, from: Data("{}".utf8))
        precondition(!JSONValue.number(1e100).display.isEmpty)

        let passthrough = CLIArgs.full(["lane", "run", "job", "--", "tool", "--host", "payload", "--json"], host: "box-a")
        precondition(passthrough == ["lane", "run", "job", "--host", "box-a", "--json", "--", "tool", "--host", "payload", "--json"])
        let answer = CLIArgs.full(["answer", "d-example", "--text", "--", "--operator"], host: "box-a")
        precondition(answer == ["answer", "d-example", "--text=--", "--operator", "--host", "box-a", "--json"])
        let message = CLIArgs.full(["send", "worker", "--text", "--host"], host: "box-a")
        precondition(message == ["send", "worker", "--text=--host", "--host", "box-a", "--json"])
        precondition(CLIArgs.full(["status", "--host=all"], host: "box-a") == ["status", "--host=all", "--json"])
        let environment = CLIArgs.environment(["TMUX": "foreign", "AIRSHIP_UNIT": "unit", "AIRSHIP_CALLER": "forwarded", "AIRSHIP_FORWARDED": "1"])
        precondition(environment["AIRSHIP_CALLER"] == nil && environment["AIRSHIP_FORWARDED"] == nil)
        precondition(environment["TMUX"] == nil && environment["AIRSHIP_UNIT"] == nil && environment["AIRSHIP_CLIENT"] == "app")

        let failed = CLIArgs.envelope(from: Data("{\"event\":{}}\n{\"ok\":false,\"error\":{\"code\":\"decision_moving\"}}\n".utf8))
        precondition(failed?.code == "decision_moving")
        guard case .host(let id, _, _) = FeedParser.parse(Data(#"{"event":{"host":"box-a","type":"host","data":{}}}"#.utf8)).0 else { fatalError("missing fields broke feed") }
        precondition(id == "box-a")
        guard case .invalid = FeedParser.parse(Data(#"{"schema":"airship/v2","event":{}}"#.utf8)).0 else { fatalError("accepted incompatible schema") }

        let large = await Shell.run("/bin/sh", ["-c", "i=0; while [ $i -lt 10000 ]; do printf 'stdout line abcdefghijklmnop\\n'; printf 'stderr line abcdefghijklmnop\\n' >&2; i=$((i+1)); done"], timeout: 10)
        precondition(large.ok && large.out.count > 200000 && large.err.count > 200000)
        let start = ProcessInfo.processInfo.systemUptime
        let timeout = await Shell.run("/bin/sh", ["-c", "trap '' TERM; while :; do :; done"], timeout: 0.1)
        precondition(timeout.timedOut && ProcessInfo.processInfo.systemUptime - start < 3)
        // A child can exit while a grandchild keeps stdout open. The timeout covers EOF too.
        let inherited = await Shell.run("/bin/sh", ["-c", "/bin/sleep 1 & exit 0"], timeout: 0.1)
        precondition(inherited.timedOut)
        let missing = await Shell.run("/nonexistent/airship-test", [], timeout: 1)
        precondition(!missing.ok)
        try await checkFeed()
        print("Swift protocol and process regressions passed")
    }

    @MainActor static func checkFeed() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship"), starts = dir.appendingPathComponent("starts")
        let frame = #"{"schema":"airship/v1","event":{"type":"host","host":"box-a","data":{"id":"box-a","reachable":true}}}"#
        let body = "#!/bin/sh\nprintf 'start\\n' >> " + Shell.q(starts.path) + "\nprintf '%s\\n' " + Shell.q(frame) + "\nwhile IFS= read -r line; do printf '%s\\n' " + Shell.q(frame) + "; done\n"
        try body.write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        var frames = 0, beats = 0, intervals: [Int] = []
        let feed = Feed(path: script.path, fixtures: nil, onLine: { line in
            if case .host = line { frames += 1 }
            if case .beat = line { beats += 1 }
        }, onState: { _ in }, onInterval: { intervals.append($0) })
        defer { feed.stop() }
        feed.start(interval: 5); feed.start(interval: 5)
        for _ in 0..<100 where frames == 0 { try await Task.sleep(nanoseconds: 10_000_000) }
        precondition(frames == 1 && intervals == [5])
        feed.refresh()
        for _ in 0..<100 where beats == 0 { try await Task.sleep(nanoseconds: 10_000_000) }
        precondition(frames == 1 && beats == 1)
        let invocations = try String(contentsOf: starts, encoding: .utf8).split(separator: "\n")
        precondition(invocations.count == 1)
        feed.stop()
        try await Task.sleep(nanoseconds: 50_000_000)
    }
}
