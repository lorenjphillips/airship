import Foundation

/// The one long-lived status process (§2.2): `airship status --host all --watch --interval N --json`.
/// Lines are decoded off the main actor; a host frame is delivered only when it differs from the last.

enum FeedLine {
    case host(id: String, status: HostStatus, ts: Double?)
    case beat(id: String, ts: Double?)
    case hostError(id: String, error: BriefError, ts: Double?)
    case resync
    case final(Envelope)
    case invalid(String)
}

private struct FeedEvent: Decodable {
    var type: String?
    var host: String?
    var ts: Double?
    var data: JSONValue?
    var error: BriefError?
    var reachable: Bool?
}

private struct FeedEnvelope: Decodable {
    var schema: String?
    var ok: Bool?
    var host: String?
    var event: FeedEvent?
}

enum FeedParser {
    /// Parse one stdout line. `hash` is the frame's content hash, for the per-host diff.
    static func parse(_ line: Data) -> (FeedLine, hash: Int?) {
        guard let env = try? JSONDecoder().decode(FeedEnvelope.self, from: line) else {
            return (.invalid(String(decoding: line.prefix(120), as: UTF8.self)), nil)
        }
        if let schema = env.schema, schema.split(separator: "/").first != Schema.id.split(separator: "/").first
            || schema.split(separator: "/").last != Schema.id.split(separator: "/").last {
            return (.invalid("schema \(schema)"), nil)
        }
        if env.ok != nil {
            return (.final((try? JSONDecoder().decode(Envelope.self, from: line)) ?? .local("internal", "unreadable final envelope")), nil)
        }
        guard let e = env.event else { return (.invalid("no event"), nil) }
        let id = e.host ?? env.host ?? ""
        switch e.type {
        case "host":
            guard let data = e.data, var status = data.decode(HostStatus.self) else { return (.invalid("undecodable host frame for \(id)"), nil) }
            if status.id == nil { status.id = id }
            var h = Hasher()
            h.combine(data)
            return (.host(id: status.id ?? id, status: status, ts: e.ts), h.finalize())
        case "host_beat":
            return (.beat(id: id, ts: e.ts), nil)
        case "host_error":
            if ["resync_required", "cursor_expired"].contains(e.error?.code ?? "") { return (.resync, nil) }
            var error = e.error ?? BriefError(code: "unreachable", message: "no response", hint: nil)
            error.reachable = e.reachable
            return (.hostError(id: id, error: error, ts: e.ts), nil)
        case "resync_required":
            return (.resync, nil)
        default:
            return (.invalid("event type \(e.type ?? "nil")"), nil)
        }
    }
}

/// Restart delays after the feed exits: 1, 2, 5, 10, 10… s.
enum Backoff {
    static let steps: [TimeInterval] = [1, 2, 5, 10]
    static func delay(attempt: Int) -> TimeInterval { steps[min(max(attempt, 0), steps.count - 1)] }
}

/// 5 s while the window is visible, 15 s hidden or locked; switching restarts the feed at most once per 30 s.
enum IntervalPolicy {
    static let minGap: TimeInterval = 30
    static func desired(visible: Bool, locked: Bool) -> Int { visible && !locked ? 5 : 15 }
    /// Seconds to wait before a switch may restart the feed (0 = now).
    static func wait(lastRestart: Date?, now: Date) -> TimeInterval {
        guard let last = lastRestart else { return 0 }
        return max(0, minGap - now.timeIntervalSince(last))
    }
}

/// Per-host frame hashes: a frame is applied only when its hash differs from that host's last one.
struct FrameDiff {
    private(set) var last: [String: Int] = [:]
    mutating func isNew(_ host: String, _ hash: Int) -> Bool {
        if last[host] == hash { return false }
        last[host] = hash
        return true
    }
    mutating func forget(_ host: String) { last.removeValue(forKey: host) }
}

final class FeedDelivery: @unchecked Sendable {
    private let lock = NSLock()
    private var generation = 0
    func advance() { lock.withLock { generation += 1 } }
    func capture() -> Int { lock.withLock { generation } }
    func accepts(_ value: Int) -> Bool { lock.withLock { generation == value } }
}

final class Feed: @unchecked Sendable {
    typealias Handler = @MainActor (FeedLine) -> Void
    typealias StateHandler = @MainActor (_ up: Bool) -> Void

    private let path: String?
    private let fixtures: URL?
    private let onLine: Handler
    private let onState: StateHandler
    private let onInterval: @MainActor (Int) -> Void
    private let queue = DispatchQueue(label: "airship.feed")
    private let delivery = FeedDelivery()
    private var process: Process?
    private var stdin: FileHandle?
    private var stdout: FileHandle?
    private var buffer = Data()
    private var diff = FrameDiff()
    private var attempt = 0
    private var stopped = true
    private var generation = 0
    private(set) var interval = 5
    private var lastRestart: Date?
    private var pendingSwitch: DispatchWorkItem?
    private var mockHosts: [String] = []
    private var mockTimer: DispatchSourceTimer?

    /// `path`: the CLI; `fixtures`: play back `status.jsonl` instead (mock mode).
    init(path: String?, fixtures: URL?, onLine: @escaping Handler, onState: @escaping StateHandler, onInterval: @escaping @MainActor (Int) -> Void = { _ in }) {
        self.path = path
        self.fixtures = fixtures
        self.onLine = onLine
        self.onState = onState
        self.onInterval = onInterval
    }

    func start(interval: Int) {
        queue.async {
            guard self.stopped else { return }
            self.interval = interval
            self.stopped = false
            self.launch()
        }
    }

    func stop() {
        delivery.advance()
        queue.async {
            self.stopped = true
            self.delivery.advance()
            self.generation += 1
            self.pendingSwitch?.cancel()
            self.mockTimer?.cancel()
            self.teardown()
        }
    }

    /// Restart now (after wake): a fresh process, no backoff.
    func restart() {
        delivery.advance()
        queue.async {
            guard !self.stopped else { return }
            self.attempt = 0
            self.relaunch()
        }
    }

    /// Ask every host for an immediate frame (after each action).
    func refresh() {
        queue.async {
            guard !self.stopped else { return }
            if self.fixtures != nil { self.emitMockBeats(); return }
            guard let stdin = self.stdin else { self.attempt = 0; self.relaunch(); return }
            // A full pipe already contains pending refreshes. Never block the
            // queue that owns reconnect, stdout consumption and shutdown.
            let bytes = Array("refresh\n".utf8)
            let count = bytes.withUnsafeBytes { write(stdin.fileDescriptor, $0.baseAddress, $0.count) }
            if count < 0 && (errno == EAGAIN || errno == EINTR) { return }
            if count != bytes.count { self.attempt = 0; self.relaunch() }
        }
    }

    func verify(_ host: String) {
        queue.async {
            guard !self.stopped else { return }
            self.diff.forget(host)
        }
        refresh()
    }

    func setInterval(_ desired: Int) {
        queue.async { [self] in
            self.pendingSwitch?.cancel()
            guard desired != self.interval, !self.stopped else { return }
            let wait = IntervalPolicy.wait(lastRestart: self.lastRestart, now: Date())
            let work = DispatchWorkItem { [weak self] in
                guard let self, !self.stopped, self.interval != desired else { return }
                self.interval = desired
                self.relaunch()
            }
            self.pendingSwitch = work
            self.queue.asyncAfter(deadline: .now() + wait, execute: work)
        }
    }

    // MARK: Process (on `queue`)

    private func relaunch() {
        delivery.advance()
        generation += 1
        deliverState(false)
        teardown()
        mockTimer?.cancel()
        launch()
    }

    /// Detach and end the current process. A pipe's readability handler fires on every pass of its
    /// monitor once the writer is gone, so a handler left installed on a dead pipe spins a core forever.
    private func teardown() {
        stdout?.readabilityHandler = nil
        try? stdout?.close()
        stdout = nil
        try? stdin?.close()
        stdin = nil
        process?.terminationHandler = nil
        if process?.isRunning == true { process?.terminate() }
        process = nil
    }

    private func launch() {
        let activeInterval = interval, handler = onInterval
        let delivery = delivery, epoch = delivery.capture()
        DispatchQueue.main.async { MainActor.assumeIsolated { if delivery.accepts(epoch) { handler(activeInterval) } } }
        lastRestart = Date()
        if let fixtures { return playMock(fixtures) }
        guard let path else { return deliverState(false) }
        diff = FrameDiff()
        let gen = generation
        let p = Process()
        p.executableURL = URL(fileURLWithPath: path)
        p.arguments = ["status", "--host", "all", "--watch", "--interval", String(interval), "--json"]
        p.environment = CLIArgs.environment()
        let inPipe = Pipe(), outPipe = Pipe()
        #if os(macOS)
        _ = fcntl(inPipe.fileHandleForWriting.fileDescriptor, F_SETNOSIGPIPE, 1)
        #endif
        let inputFD = inPipe.fileHandleForWriting.fileDescriptor
        _ = fcntl(inputFD, F_SETFL, fcntl(inputFD, F_GETFL) | O_NONBLOCK)
        p.standardInput = inPipe
        p.standardOutput = outPipe
        p.standardError = FileHandle.nullDevice
        buffer = Data()
        outPipe.fileHandleForReading.readabilityHandler = { [weak self] fh in
            let chunk = fh.availableData
            // EOF: stop monitoring here, whatever the generation; a stale pipe must never keep firing.
            if chunk.isEmpty { fh.readabilityHandler = nil; return }
            guard let self else { fh.readabilityHandler = nil; return }
            self.queue.async {
                guard gen == self.generation else { return }
                self.consume(chunk)
            }
        }
        p.terminationHandler = { [weak self] _ in
            outPipe.fileHandleForReading.readabilityHandler = nil
            guard let self else { return }
            self.queue.async {
                guard gen == self.generation, !self.stopped else { return }
                self.teardown()
                self.scheduleRestart(generation: gen)
            }
        }
        do {
            try p.run()
            process = p
            stdin = inPipe.fileHandleForWriting
            stdout = outPipe.fileHandleForReading
        } catch {
            NSLog("Airship: feed failed to start: \(error.localizedDescription)")
            outPipe.fileHandleForReading.readabilityHandler = nil
            scheduleRestart(generation: gen)
        }
    }

    private func scheduleRestart(generation gen: Int) {
        deliverState(false)
        let delay = Backoff.delay(attempt: attempt)
        attempt += 1
        queue.asyncAfter(deadline: .now() + delay) { [weak self] in
            guard let self, gen == self.generation, !self.stopped else { return }
            self.generation += 1
            self.delivery.advance()
            self.launch()
        }
    }

    private func consume(_ chunk: Data) {
        buffer.append(chunk)
        if buffer.count > 16 * 1_048_576 {
            deliver(.invalid("status frame exceeds stream limit"))
            deliverState(false)
            relaunch()
            return
        }
        while let nl = buffer.firstIndex(of: UInt8(ascii: "\n")) {
            let line = buffer[buffer.startIndex..<nl]
            buffer.removeSubrange(buffer.startIndex...nl)
            if !line.isEmpty { handle(Data(line)) }
        }
    }

    private func handle(_ line: Data) {
        let (parsed, hash) = FeedParser.parse(line)
        switch parsed {
        case .invalid(let why):
            NSLog("Airship: feed decode error: \(why)")
            return
        case .host(let id, _, _):
            attempt = 0
            deliverState(true)
            if let hash, !diff.isNew(id, hash) { return deliver(.beat(id: id, ts: nil)) }
        case .beat:
            attempt = 0
            deliverState(true)
        case .hostError(let id, _, _):
            diff.forget(id)
            deliverState(true)
        case .resync:
            resynchronize()
            return
        case .final(let envelope):
            if ["resync_required", "cursor_expired"].contains(envelope.code ?? "") {
                resynchronize()
                return
            }
        }
        deliver(parsed)
    }

    private func resynchronize() {
        delivery.advance()
        generation += 1
        diff = FrameDiff()
        deliver(.resync)
        teardown()
        scheduleRestart(generation: generation)
    }

    private func deliver(_ line: FeedLine) {
        let h = onLine, delivery = delivery, epoch = delivery.capture()
        DispatchQueue.main.async { MainActor.assumeIsolated { if delivery.accepts(epoch) { h(line) } } }
    }

    private func deliverState(_ up: Bool) {
        let h = onState, delivery = delivery, epoch = delivery.capture()
        DispatchQueue.main.async { MainActor.assumeIsolated { if delivery.accepts(epoch) { h(up) } } }
    }

    // MARK: Mock playback

    private func playMock(_ dir: URL) {
        let url = dir.appendingPathComponent("status.jsonl")
        guard let text = try? String(contentsOf: url, encoding: .utf8) else {
            NSLog("Airship: no fixture at \(url.path)")
            return deliverState(false)
        }
        mockHosts = []
        for raw in text.split(separator: "\n") where !raw.trimmingCharacters(in: .whitespaces).isEmpty {
            var line = Data(raw.utf8)
            if let v = try? JSONDecoder().decode(JSONValue.self, from: line),
               let d = try? JSONEncoder().encode(Fixtures.relativize(v)) { line = d }
            switch FeedParser.parse(line).0 {
            case .host(let id, _, _): if !mockHosts.contains(id) { mockHosts.append(id) }
            case .hostError(let id, _, _): mockHosts.removeAll { $0 == id }   // stays "not reporting"
            default: break
            }
            handle(line)
        }
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + .seconds(interval), repeating: .seconds(interval))
        timer.setEventHandler { [weak self] in self?.emitMockBeats() }
        timer.resume()
        mockTimer = timer
    }

    private func emitMockBeats() {
        for id in mockHosts { deliver(.beat(id: id, ts: Date().timeIntervalSince1970)) }
    }
}
