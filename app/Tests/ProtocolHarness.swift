import Foundation

@main struct ProtocolHarness {
    static func main() async throws {
        let decoder = JSONDecoder()
        let titled = try decoder.decode(Unit.self, from: Data(#"{"id":"box-a:fixture","name":"fixture","title":"Improve search results","title_source":"local"}"#.utf8))
        precondition(titled.visibleTitle == "Improve search results" && titled.displayName == "fixture" && titled.commandTarget == "fixture")
        precondition(titled.title_edit_supported == nil)
        let supported = try decoder.decode(Unit.self, from: Data(#"{"id":"box-a:fixture","name":"fixture","title_edit_supported":true}"#.utf8))
        precondition(supported.title_edit_supported == true)
        let future = try decoder.decode(Unit.self, from: Data(#"{"name":"fixture","title":"Future title","title_source":"future"}"#.utf8))
        precondition(future.visibleTitle == "Future title")
        let host = try decoder.decode(HostStatus.self, from: Data(#"{"id":"box-a","units":[null,7,{"name":"worker","ctx_limit":"bad"}],"permissions":{"mode":"unattended"}}"#.utf8))
        precondition(host.units?.count == 1 && host.units?.first?.name == "worker")
        precondition(host.units?.first?.ctx_limit == nil && host.permissions?.mode == "unattended")
        _ = try decoder.decode(HostStatus.self, from: Data("{}".utf8))
        for value in ["1e100", "-1e100", "-1", "101"] {
            let metrics = try decoder.decode(HostMetrics.self, from: Data(("{\"mem_free_pct\":" + value + "}").utf8))
            precondition(metrics.memoryFreePercent == nil, "Invalid memory metrics must not reach numeric UI conversion")
        }
        let healthy = try decoder.decode(HostMetrics.self, from: Data(#"{"mem_free_pct":42.5}"#.utf8))
        precondition(healthy.memoryFreePercent == 42.5)
        precondition(!JSONValue.number(1e100).display.isEmpty)

        let roster = [ModelEntry(provider: "remote", provider_name: "Research lab", id: "model_alpha-2-3", label: "Alpha Preview"),
                      ModelEntry(id: "model_alpha-2-3", label: "Native Alpha")]
        let custom = ModelDisplay(model: "model_alpha-2-3", provider: "remote", runtime: "claude", models: roster)
        precondition(custom.name == "Alpha Preview" && custom.providerName == "Research lab" && custom.brand == nil)
        precondition(custom.identifier == "model_alpha-2-3" && custom.help.contains("model_alpha-2-3"))
        let native = ModelDisplay(model: "model_alpha-2-3", runtime: "claude", models: roster)
        precondition(native.name == "Native Alpha" && native.brand == "anthropic")
        let antigravity = ModelDisplay(model: "example-model", runtime: "antigravity", models: [])
        precondition(antigravity.brand == "antigravity" && antigravity.providerName == "Google Antigravity")
        precondition(ModelDisplay(model: "example-model", provider: "other", runtime: "antigravity", models: []).brand == nil)
        let fallback = ModelDisplay(model: "gpt-family-2-3", runtime: "codex", models: [])
        precondition(fallback.name == "GPT Family 2.3" && fallback.brand == "openai")
        precondition(ModelDisplay(model: "", runtime: "custom", models: []).name == "Default model")
        precondition(ModelDisplay(model: "alpha", provider: "other", runtime: "codex", models: []).brand == nil)

        let providerRoster = HostRoster(id: "box-a", runtimes: ["synthetic": RuntimeRoster(models: roster)])
        precondition(ProviderModelChoices.runtimes(provider: "remote", model: "model_alpha-2-3", roster: providerRoster) == ["synthetic"])
        precondition(ProviderModelChoices.runtimes(provider: "missing", model: "model_alpha-2-3", roster: providerRoster).isEmpty)
        let multiRuntimeRoster = HostRoster(id: "box-a", runtimes: ["synthetic-a": RuntimeRoster(models: roster), "synthetic-b": RuntimeRoster(models: roster), "other": RuntimeRoster(models: [])])
        precondition(ProviderModelChoices.runtimes(provider: "remote", model: "model_alpha-2-3", roster: multiRuntimeRoster) == ["synthetic-a", "synthetic-b"])
        precondition(ProviderModelChoices.useArguments(runtime: "synthetic", provider: "remote", model: "alpha") == ["models", "use", "synthetic", "alpha", "--provider", "remote"])
        precondition(ProviderModelChoices.keyArguments(provider: "remote") == ["providers", "key", "remote", "--stdin"])
        let grouped = ProviderModelChoices.sorted([ModelEntry(provider: "a", provider_name: "Lab", id: "z"), ModelEntry(provider: "b", provider_name: "Lab", id: "a"), ModelEntry(provider: "a", provider_name: "Lab", id: "a")])
        precondition(grouped.compactMap(\.provider) == ["a", "a", "b"])

        let passthrough = CLIArgs.full(["lane", "run", "job", "--", "tool", "--host", "payload", "--json"], host: "box-a")
        precondition(passthrough == ["lane", "run", "job", "--host", "box-a", "--json", "--", "tool", "--host", "payload", "--json"])
        let answer = CLIArgs.full(["answer", "d-example", "--text", "--", "--operator"], host: "box-a")
        precondition(answer == ["answer", "d-example", "--text=--", "--operator", "--host", "box-a", "--json"])
        let message = CLIArgs.full(["send", "worker", "--text", "--host"], host: "box-a")
        precondition(message == ["send", "worker", "--text=--host", "--host", "box-a", "--json"])
        precondition(CLIArgs.full(["send", "immutable-unit", "--launch-id", "launch", "--conversation-revision", "0", "--queue"], host: "box-a") == ["send", "immutable-unit", "--launch-id", "launch", "--conversation-revision", "0", "--queue", "--host", "box-a", "--json"])
        precondition(CLIArgs.full(["status", "--host=all"], host: "box-a") == ["status", "--host=all", "--json"])
        let environment = CLIArgs.environment(["TMUX": "foreign", "AIRSHIP_UNIT": "unit", "AIRSHIP_CALLER": "forwarded", "AIRSHIP_FORWARDED": "1"])
        precondition(environment["AIRSHIP_CALLER"] == nil && environment["AIRSHIP_FORWARDED"] == nil)
        precondition(environment["TMUX"] == nil && environment["AIRSHIP_UNIT"] == nil && environment["AIRSHIP_CLIENT"] == "app")

        let failed = CLIArgs.envelope(from: Data("{\"event\":{}}\n{\"ok\":false,\"error\":{\"code\":\"decision_moving\"}}\n".utf8))
        precondition(failed?.code == "decision_moving")
        guard case .host(let id, _, _) = FeedParser.parse(Data(#"{"event":{"host":"box-a","type":"host","data":{}}}"#.utf8)) else { fatalError("missing fields broke feed") }
        precondition(id == "box-a")
        guard case .invalid = FeedParser.parse(Data(#"{"schema":"airship/v2","event":{}}"#.utf8)) else { fatalError("accepted incompatible schema") }

        let large = await Shell.run("/bin/sh", ["-c", "i=0; while [ $i -lt 10000 ]; do printf 'stdout line abcdefghijklmnop\\n'; printf 'stderr line abcdefghijklmnop\\n' >&2; i=$((i+1)); done"], timeout: 10)
        precondition(large.ok && large.out.count > 200000 && large.err.count > 200000)
        let start = ProcessInfo.processInfo.systemUptime
        let timeout = await Shell.run("/bin/sh", ["-c", "trap '' TERM; while :; do :; done"], timeout: 0.1)
        precondition(timeout.timedOut && ProcessInfo.processInfo.systemUptime - start < 3)
        let inherited = await Shell.run("/bin/sh", ["-c", "/bin/sleep 1 & exit 0"], timeout: 0.1)
        precondition(inherited.timedOut)
        let missing = await Shell.run("/nonexistent/airship-test", [], timeout: 1)
        precondition(!missing.ok)
        let echoed = await Shell.run("/bin/cat", [], timeout: 1, input: "input preserved\n")
        precondition(echoed.ok && String(decoding: echoed.out, as: UTF8.self) == "input preserved\n")
        let closedInput = await Shell.run("/bin/sh", ["-c", "exec 0<&-; /bin/sleep 0.1"], timeout: 1, input: String(repeating: "x", count: 262144))
        precondition(closedInput.ok, "Closed stdin must not terminate the app with SIGPIPE")
        let blockedInput = await Shell.run("/bin/sleep", ["2"], timeout: 0.1, input: String(repeating: "x", count: 262144))
        precondition(blockedInput.timedOut, "The deadline must include a child that never reads stdin")
        let cancelled = Task { await Shell.run("/bin/sh", ["-c", "printf 'operation: synthetic-operation\\n' >&2; exec /bin/sleep 30"], timeout: 30) }
        try await Task.sleep(for: .milliseconds(100))
        let cancellationStart = Date()
        cancelled.cancel()
        let cancellation = await cancelled.value
        precondition(Date().timeIntervalSince(cancellationStart) < 2 && !cancellation.ok, "Cancelled reads must release their owned process promptly")
        let unknown = CLIArgs.missingResult(cancellation, args: ["send", "worker", "--queue"])
        precondition(unknown.code == "operation_outcome_unknown" && unknown.error?.details?["operation_id"]?.string == "synthetic-operation", "Cancellation preserves accepted operation identity")
        let gate = ActionGate(limit: 1)
        let entered = await gate.enter()
        precondition(entered)
        let waiting = Task { await gate.enter() }
        try await Task.sleep(for: .milliseconds(10))
        waiting.cancel()
        let admitted = await waiting.value
        precondition(!admitted, "Cancelled reads leave the action gate without waiting for another command")
        await gate.leave()
        try await checkFeed()
        try await checkFeedExit()
        try await checkStoppedFeedDelivery()
        try await checkClosedFeedInput()
        try await checkSaturatedFeedInput()
        print("Swift protocol and process regressions passed")
    }

    @MainActor static func checkFeed() async throws {
        let dir = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent(UUID().uuidString)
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

    @MainActor static func checkFeedExit() async throws {
        let dir = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory()).appendingPathComponent("feed-exit-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship")
        let final = #"{"schema":"airship/v1","ok":false,"host":"box-a","error":{"code":"service_unavailable","message":"Handshake interrupted"}}"#
        try ("#!/bin/sh\nprintf '%s\\n' " + Shell.q(final) + "\n").write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        for _ in 0..<20 {
            var failures = 0
            let feed = Feed(path: script.path, fixtures: nil, onLine: {
                if case .final(let envelope) = $0, envelope.code == "service_unavailable" { failures += 1 }
            }, onState: { _ in })
            feed.start(interval: 5)
            for _ in 0..<50 where failures == 0 { try await Task.sleep(nanoseconds: 10_000_000) }
            feed.stop()
            precondition(failures == 1, "An exiting feed must deliver its exact final diagnostic once")
            try await Task.sleep(nanoseconds: 20_000_000)
            precondition(failures == 1, "A stopped feed must not deliver another generation")
        }
    }

    @MainActor static func checkStoppedFeedDelivery() async throws {
        let dir = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory()).appendingPathComponent("feed-stop-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship")
        try "#!/bin/sh\nprintf '%s\\n' '{\"event\":{\"type\":\"host\",\"host\":\"box-a\",\"data\":{\"id\":\"box-a\"}}}'\nwhile IFS= read -r line; do :; done\n".write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        var delivered = 0
        let feed = Feed(path: script.path, fixtures: nil, onLine: { _ in delivered += 1 }, onState: { _ in })
        feed.start(interval: 5)
        func holdMainActor() { Thread.sleep(forTimeInterval: 0.3) }
        holdMainActor()
        feed.stop()
        try await Task.sleep(nanoseconds: 100_000_000)
        precondition(delivered == 0, "Callbacks queued before stop must not reach the closed app generation")
    }

    @MainActor static func checkClosedFeedInput() async throws {
        let dir = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent("airship-feed-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship")
        let frame = #"{"event":{"type":"host","host":"box-a","data":{"id":"box-a"}}}"#
        let body = "#!/bin/sh\nexec 0<&-\nprintf '%s\\n' " + Shell.q(frame) + "\n/bin/sleep 0.3\n"
        try body.write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        var reports = 0
        let feed = Feed(path: script.path, fixtures: nil, onLine: { switch $0 { case .host, .beat: reports += 1; default: break } }, onState: { _ in })
        feed.start(interval: 5)
        for _ in 0..<100 where reports == 0 { try await Task.sleep(nanoseconds: 5_000_000) }
        feed.refresh()
        for _ in 0..<100 where reports < 2 { try await Task.sleep(nanoseconds: 5_000_000) }
        let refreshed = reports
        feed.stop()
        try await Task.sleep(nanoseconds: 350_000_000)
        precondition(refreshed >= 2, "A broken refresh pipe must reconnect without terminating the app")
    }

    @MainActor static func checkSaturatedFeedInput() async throws {
        let dir = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent("airship-feed-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship")
        try "#!/bin/sh\nexec /bin/sleep 2\n".write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        var launches = 0
        let feed = Feed(path: script.path, fixtures: nil, onLine: { _ in }, onState: { _ in }, onInterval: { _ in launches += 1 })
        feed.start(interval: 5)
        for _ in 0..<100 where launches == 0 { try await Task.sleep(nanoseconds: 5_000_000) }
        let start = ProcessInfo.processInfo.systemUptime
        for _ in 0..<20000 { feed.refresh() }
        feed.restart()
        for _ in 0..<600 where launches < 2 { try await Task.sleep(nanoseconds: 5_000_000) }
        let elapsed = ProcessInfo.processInfo.systemUptime - start
        feed.stop()
        try await Task.sleep(nanoseconds: 50_000_000)
        FileHandle.standardError.write(Data("Saturated feed restart: \(elapsed) seconds\n".utf8))
        precondition(launches >= 2 && elapsed < 1, "Refresh backpressure must not block reconnect/stop")
    }
}
