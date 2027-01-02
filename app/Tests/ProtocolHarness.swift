import Foundation

@main struct ProtocolHarness {
    static func main() async throws {
        let decoder = JSONDecoder()
        precondition(RuntimeName.refreshUnavailable("claude") == nil)
        precondition(RuntimeName.refreshUnavailable("antigravity") != nil)
        precondition(RuntimeName.refreshUnavailable("codex") == nil)
        let restricted = try decoder.decode(Unit.self, from: Data(#"{"caps":{"refresh":false,"auto":true},"caps_reason":"Refresh unavailable"}"#.utf8))
        precondition(restricted.caps?.refresh == false && restricted.caps?.canToggleAuto == true)
        precondition(restricted.caps_reason == "Refresh unavailable")
        let legacy = try decoder.decode(Unit.self, from: Data(#"{"caps":{"refresh":true}}"#.utf8))
        precondition(legacy.caps?.canToggleAuto == true)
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
        precondition(timeout.timedOut && ProcessInfo.processInfo.systemUptime - start < 3, "The shell deadline includes launch and forced termination of a child ignoring TERM")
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
        let dir = try makeFeedDirectory()
        defer { try? FileManager.default.removeItem(at: dir) }
        let accepted = dir.appendingPathComponent("accepted")
        let cancelled = Task { await Shell.run("/bin/sh", ["-c", "printf 'operation: synthetic-operation\\n' >&2; : > " + Shell.q(accepted.path) + "; exec /bin/sleep 30"], timeout: 30) }
        let ready = try await FixtureEvent.waitUntil { FileManager.default.fileExists(atPath: accepted.path) }
        let cancellationStart = ContinuousClock.now
        cancelled.cancel()
        let cancellation = await cancelled.value
        precondition(ready, "The child must report acceptance before cancellation")
        precondition(cancellationStart.duration(to: .now) < .seconds(2) && !cancellation.ok, "Cancelled reads must release their owned process promptly")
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
        checkFeedBackpressure()
        checkFeedFragments()
        try checkFeedPipeBackpressure()
        try await checkFeedResync()
        try await checkFeed()
        try await checkFeedExit()
        try await checkStalledReconnect()
        try await checkStoppedFeedDelivery()
        try await checkClosedFeedInput()
        try await checkSaturatedFeedInput()
        print("Swift protocol and process regressions passed")
    }

    static func checkFeedBackpressure() {
        let delivery = FeedDelivery()
        let session = delivery.capture()
        var scheduled = 0
        func send(_ update: FeedUpdate) {
            if delivery.enqueue(update, session: session) { scheduled += 1 }
        }
        let error = BriefError(code: "transport", message: "offline")
        send(.launch(5))
        send(.line(.host(id: "b", status: HostStatus(id: "b"), ts: 0)))
        for n in 1...10_000 {
            var status = HostStatus(id: "a")
            status.label = "snapshot-\(n)"
            send(.line(.hostError(id: "a", error: error, ts: Double(n))))
            send(.line(.host(id: "a", status: status, ts: Double(n))))
            send(.line(.beat(id: "a", ts: Double(n))))
            send(.line(.hostError(id: "b", error: error, ts: Double(n))))
            send(.line(.beat(id: "b", ts: Double(n))))
        }
        send(.line(.final(.local("failed", "diagnostic"))))
        send(.down)
        let (epoch, batch) = delivery.take()
        precondition(scheduled == 1 && batch.count == 9)
        guard case .launch(5) = batch[0],
              case .line(.host("b", _, 0)) = batch[1],
              case .line(.hostError("a", _, 10_000)) = batch[2],
              case .line(.host("a", let latest, 10_000)) = batch[3],
              case .line(.beat("a", 10_000)) = batch[4],
              case .line(.hostError("b", _, 10_000)) = batch[5],
              case .line(.beat("b", 10_000)) = batch[6],
              case .line(.final(let envelope)) = batch[7],
              case .down = batch[8] else { fatalError("Feed order changed during a stall") }
        precondition(latest.label == "snapshot-10000" && envelope.code == "failed")
        send(.launch(5))
        let inFlight = batch.compactMap { delivery.current($0, from: epoch) }
        precondition(inFlight.count == 4)
        guard case .line(.hostError("a", _, _)) = inFlight[0],
              case .line(.hostError("b", _, _)) = inFlight[1],
              case .line(.final(let diagnostic)) = inFlight[2],
              case .down = inFlight[3], diagnostic == envelope
        else { fatalError("Reconnect during a drain must preserve disconnects and diagnostics only") }
        send(.line(.beat(id: "old", ts: 1)))
        send(.line(.resync))
        send(.down)
        send(.launch(15))
        send(.line(.beat(id: "new", ts: 2)))
        let (next, resumed) = delivery.take()
        precondition(delivery.current(.down, from: epoch) == nil && delivery.current(.down, from: next) != nil)
        precondition(scheduled == 2 && resumed.count == 4)
        guard case .line(.resync) = resumed[0], case .down = resumed[1],
              case .launch(15) = resumed[2], case .line(.beat("new", 2)) = resumed[3]
        else { fatalError("Lost resync across reconnect") }
        send(.line(.host(id: "old", status: HostStatus(id: "old"), ts: 3)))
        send(.down)
        let replacement = delivery.restart()
        send(.line(.host(id: "late", status: HostStatus(id: "late"), ts: 4)))
        let (_, restarted) = delivery.take()
        guard restarted.count == 1, case .down = restarted[0] else {
            fatalError("An explicit restart must discard queued and late snapshots while preserving the outage")
        }
        precondition(delivery.enqueue(.launch(15), session: replacement))
        delivery.stop()
        send(.launch(5))
        precondition(delivery.current(.down, from: next) == nil && delivery.take().1.isEmpty)
        precondition(delivery.enqueue(.launch(15), session: delivery.capture()))
        var diff = FrameDiff()
        precondition(diff.accepts("a", timestamp: 5))
        precondition(!diff.accepts("a", timestamp: 4) && diff.accepts("b", timestamp: 2))
    }

    static func checkFeedPipeBackpressure() throws {
        let pipe = Pipe()
        let queue = DispatchQueue(label: "feed-test")
        let entered = DispatchSemaphore(value: 0), resume = DispatchSemaphore(value: 0)
        let finished = DispatchSemaphore(value: 0)
        var count = 0
        let input = FeedInput(pipe.fileHandleForReading, queue: queue, receive: { line in
            dispatchPrecondition(condition: .onQueue(queue))
            if count == 0 {
                entered.signal()
                precondition(resume.wait(timeout: .now() + 3) == .success)
            }
            precondition(line == Data("x".utf8))
            count += 1
        }, ended: { oversized in
            precondition(!oversized)
            finished.signal()
        })
        guard let input else { fatalError("Pipe monitor failed") }
        defer { input.cancel() }
        let writer = pipe.fileHandleForWriting
        let fd = writer.fileDescriptor
        precondition(fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK) == 0)
        try writer.write(contentsOf: Data("x\n".utf8))
        precondition(entered.wait(timeout: .now() + 3) == .success)
        let block = Array(String(repeating: "x\n", count: 256).utf8)
        var written = 0
        while written < 4 * 1_048_576 {
            let n = write(fd, block, block.count)
            if n < 0 && errno == EAGAIN { break }
            precondition(n == block.count)
            written += n
        }
        precondition(written > 0 && written < 4 * 1_048_576, "A stalled decoder must backpressure stdout")
        try writer.close()
        resume.signal()
        precondition(finished.wait(timeout: .now() + 3) == .success)
        precondition(count == 1 + written / 2, "All complete lines must drain before EOF")
    }

    static func checkFeedFragments() {
        let frame = Data(#"{"event":{"type":"host","host":"box-a","data":{"label":"飛行"}}}"#.utf8)
        let input = FeedFrames(limit: frame.count)
        var received: [Data] = []
        func accept(_ data: Data) -> Bool { received.append(data); return true }
        for byte in frame {
            precondition(input.consume(Data([byte]), receive: accept))
        }
        precondition(received.isEmpty)
        precondition(input.consume(Data("\n\n".utf8) + frame + Data("\na\nb".utf8), receive: accept))
        precondition(input.consume(Data("c\n".utf8), receive: accept))
        precondition(received == [frame, frame, Data("a".utf8), Data("bc".utf8)])
        precondition(input.consume(frame, receive: accept))
        precondition(!input.consume(Data("x\n".utf8), receive: accept) && received.count == 4)
    }

    static func makeFeedDirectory() throws -> URL {
        let work = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
        let dir = work.appendingPathComponent("feed-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: false)
        return dir
    }

    @MainActor static func checkFeedResync() async throws {
        let dir = try makeFeedDirectory()
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship")
        let body = #"""
        #!/bin/sh
        printf '%s\n' '{"event":{"type":"resync_required"}}' '{"event":{"type":"host_beat","host":"obsolete"}}'
        """#
        try body.write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        let resync = FixtureEvent(), disconnected = FixtureEvent()
        var events: [String] = []
        let feed = Feed(path: script.path, fixtures: nil, onLine: {
            if case .resync = $0 { events.append("resync"); resync.signal() } else { events.append("obsolete") }
        }, onState: { up in
            events.append(up ? "up" : "down")
            if !up { disconnected.signal() }
        })
        defer { feed.stop() }
        let start = ContinuousClock.now
        feed.start(interval: 5)
        let first = await resync.wait("resync")
        await disconnected.wait("disconnect after resync")
        print("Feed resync in \(start.duration(to: first))")
        precondition(events == ["resync", "down"])
    }

    @MainActor static func checkFeed() async throws {
        let dir = try makeFeedDirectory()
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship"), starts = dir.appendingPathComponent("starts")
        let frame = #"{"schema":"airship/v1","event":{"type":"host","host":"box-a","data":{"id":"box-a","reachable":true}}}"#
        let body = "#!/bin/sh\nprintf 'start\\n' >> " + Shell.q(starts.path) + "\nprintf '%s\\n' " + Shell.q(frame) + "\nwhile IFS= read -r line; do printf '%s\\n' " + Shell.q(frame) + "; done\n"
        try body.write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        let frameReceived = FixtureEvent(), refreshed = FixtureEvent()
        var frames = 0, beats = 0, intervals: [Int] = []
        let feed = Feed(path: script.path, fixtures: nil, onLine: { line in
            if case .host = line { frames += 1; frameReceived.signal() }
            if case .beat = line { beats += 1; refreshed.signal() }
        }, onState: { _ in }, onInterval: { intervals.append($0) })
        defer { feed.stop() }
        let start = ContinuousClock.now
        feed.start(interval: 5); feed.start(interval: 5)
        let first = await frameReceived.wait("first host frame")
        print("Feed host in \(start.duration(to: first))")
        precondition(frames == 1 && intervals == [5])
        feed.refresh()
        await refreshed.wait("refresh beat")
        precondition(frames == 1 && beats == 1)
        let invocations = try String(contentsOf: starts, encoding: .utf8).split(separator: "\n")
        precondition(invocations.count == 1)
        feed.stop()
        try await Task.sleep(nanoseconds: 50_000_000)
    }

    @MainActor static func checkFeedExit() async throws {
        let dir = try makeFeedDirectory()
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship")
        let final = #"{"schema":"airship/v1","ok":false,"host":"box-a","error":{"code":"service_unavailable","message":"Handshake interrupted"}}"#
        try ("#!/bin/sh\nprintf '%s\\n' " + Shell.q(final) + "\n").write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        for _ in 0..<20 {
            let exited = FixtureEvent()
            var failures = 0
            let feed = Feed(path: script.path, fixtures: nil, onLine: {
                if case .final(let envelope) = $0, envelope.code == "service_unavailable" { failures += 1 }
            }, onState: { if !$0 { exited.signal() } })
            feed.start(interval: 5)
            await exited.wait("feed exit")
            feed.stop()
            precondition(failures == 1, "An exiting feed must deliver its exact final diagnostic once")
            try await Task.sleep(nanoseconds: 20_000_000)
            precondition(failures == 1, "A stopped feed must not deliver another generation")
        }
    }

    @MainActor static func checkStalledReconnect() async throws {
        let dir = try makeFeedDirectory()
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship")
        let ready = dir.appendingPathComponent("ready")
        let body = #"""
        #!/bin/sh
        cd "$(dirname "$0")" || exit 1
        if [ ! -f started ]; then
            : > started
            printf '%s\n' '{"event":{"type":"host","host":"old","data":{}}}' \
                '{"event":{"type":"host_beat","host":"old"}}' \
                '{"event":{"type":"host","host":"recovering","data":{"reachable":false}}}' \
                '{"ok":false,"error":{"code":"transport","message":"lost"},"data":{"hosts":[{"id":"old"}]}}'
            exit 1
        fi
        printf '%s\n' '{"event":{"type":"host","host":"recovering","data":{"reachable":true}}}'
        printf x > ready
        read -r line
        """#
        try body.write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        let recovered = FixtureEvent()
        var events: [String] = []
        let feed = Feed(path: script.path, fixtures: nil, onLine: {
            switch $0 {
            case .host("recovering", let status, _):
                events.append(status.reachable == false ? "offline" : "recovered")
                if status.reachable != false { recovered.signal() }
            case .final(let envelope) where envelope.code == "transport" && envelope.data == nil: events.append("lost")
            default: events.append("unexpected")
            }
        }, onState: { events.append($0 ? "up" : "down") }, onInterval: { _ in events.append("launch") })
        defer { feed.stop() }
        try FixtureMarker(path: ready).waitWhileStallingMainActor { feed.start(interval: 5) }
        await recovered.wait("reconnected host")
        precondition(events == ["up", "offline", "lost", "down", "launch", "up", "recovered"], "Unexpected reconnect order: \(events)")
    }

    @MainActor static func checkStoppedFeedDelivery() async throws {
        let dir = try makeFeedDirectory()
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship")
        let ready = dir.appendingPathComponent("ready")
        let frame = #"{"event":{"type":"host","host":"box-a","data":{"id":"box-a"}}}"#
        let body = "#!/bin/sh\nprintf '%s\\n' " + Shell.q(frame) + "\nprintf x > " + Shell.q(ready.path) + "\nwhile IFS= read -r line; do :; done\n"
        try body.write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        var delivered = 0
        let feed = Feed(path: script.path, fixtures: nil, onLine: { _ in delivered += 1 }, onState: { _ in })
        try FixtureMarker(path: ready).waitWhileStallingMainActor { feed.start(interval: 5) }
        func holdMainActor() { Thread.sleep(forTimeInterval: 0.3) }
        holdMainActor()
        feed.stop()
        try await Task.sleep(nanoseconds: 100_000_000)
        precondition(delivered == 0, "Callbacks queued before stop must not reach the closed app generation")

        var closing: Feed?
        let closed = FixtureEvent()
        var stopped = false
        closing = Feed(path: script.path, fixtures: nil, onLine: { _ in delivered += 1 }, onState: { up in
            if up {
                closing?.stop()
                stopped = true
                closed.signal()
            }
        })
        defer { closing?.stop(); closing = nil }
        closing?.start(interval: 5)
        await closed.wait("stop inside feed callback")
        precondition(stopped && delivered == 0, "Stopping in a state callback must invalidate the rest of the drain")
    }

    @MainActor static func checkClosedFeedInput() async throws {
        let dir = try makeFeedDirectory()
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship")
        let frame = #"{"event":{"type":"host","host":"box-a","data":{"id":"box-a"}}}"#
        let body = "#!/bin/sh\nexec 0<&-\nprintf '%s\\n' " + Shell.q(frame) + "\nexec /bin/sleep 30\n"
        try body.write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        var reports = 0
        let first = FixtureEvent(), next = FixtureEvent()
        let feed = Feed(path: script.path, fixtures: nil, onLine: {
            switch $0 {
            case .host, .beat:
                reports += 1
                (reports == 1 ? first : next).signal()
            default: break
            }
        }, onState: { _ in })
        feed.start(interval: 5)
        await first.wait("report after stdin closed")
        feed.refresh()
        await next.wait("report after broken pipe refresh")
        let refreshed = reports
        feed.stop()
        try await Task.sleep(nanoseconds: 350_000_000)
        precondition(refreshed >= 2, "A broken refresh pipe must reconnect without terminating the app")
    }

    @MainActor static func checkSaturatedFeedInput() async throws {
        let dir = try makeFeedDirectory()
        defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship")
        let frame = #"{"event":{"type":"host","host":"box-a","data":{}}}"#
        try ("#!/bin/sh\nprintf '%s\\n' " + Shell.q(frame) + "\nexec /bin/sleep 2\n").write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        var launches = 0
        let ready = FixtureEvent(), restarted = FixtureEvent()
        let feed = Feed(path: script.path, fixtures: nil, onLine: {
            if case .host = $0 { ready.signal() }
        }, onState: { _ in }, onInterval: { _ in
            launches += 1
            if launches == 2 { restarted.signal() }
        })
        feed.start(interval: 5)
        await ready.wait("saturated pipe fixture ready")
        let start = ContinuousClock.now
        for _ in 0..<20000 { feed.refresh() }
        feed.restart()
        let launch = await restarted.wait("restart under backpressure")
        let elapsed = start.duration(to: launch)
        feed.stop()
        try await Task.sleep(nanoseconds: 50_000_000)
        print("Saturated feed restart in \(elapsed)")
        precondition(launches >= 2 && elapsed < .seconds(1), "Refresh backpressure must not block reconnect/stop")
    }
}
