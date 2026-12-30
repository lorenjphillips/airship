import Foundation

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
    var data: HostStatus?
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
    static func parse(_ line: Data) -> FeedLine {
        guard let env = try? JSONDecoder().decode(FeedEnvelope.self, from: line) else {
            return .invalid(String(decoding: line.prefix(120), as: UTF8.self))
        }
        if let schema = env.schema, schema.split(separator: "/").first != Schema.id.split(separator: "/").first
            || schema.split(separator: "/").last != Schema.id.split(separator: "/").last {
            return .invalid("schema \(schema)")
        }
        if env.ok != nil {
            return .final((try? JSONDecoder().decode(Envelope.self, from: line)) ?? .local("internal", "unreadable final envelope"))
        }
        guard let e = env.event else { return .invalid("no event") }
        let id = e.host ?? env.host ?? ""
        switch e.type {
        case "host":
            guard var status = e.data else { return .invalid("undecodable host frame for \(id)") }
            if status.id == nil { status.id = id }
            return .host(id: status.id ?? id, status: status, ts: e.ts)
        case "host_beat":
            return .beat(id: id, ts: e.ts)
        case "host_error":
            if ["resync_required", "cursor_expired"].contains(e.error?.code ?? "") { return .resync }
            var error = e.error ?? BriefError(code: "unreachable", message: "no response", hint: nil)
            error.reachable = e.reachable
            return .hostError(id: id, error: error, ts: e.ts)
        case "resync_required":
            return .resync
        default:
            return .invalid("event type \(e.type ?? "nil")")
        }
    }
}

enum Backoff {
    static let steps: [TimeInterval] = [1, 2, 5, 10]
    static func delay(attempt: Int) -> TimeInterval { steps[min(max(attempt, 0), steps.count - 1)] }
}

enum IntervalPolicy {
    static let minGap: TimeInterval = 30
    static func desired(visible: Bool, locked: Bool) -> Int { visible && !locked ? 5 : 15 }
    static func wait(lastRestart: Date?, now: Date) -> TimeInterval {
        guard let last = lastRestart else { return 0 }
        return max(0, minGap - now.timeIntervalSince(last))
    }
}

struct FrameDiff {
    private(set) var last: [String: HostStatus] = [:]
    private var timestamps: [String: Double] = [:]

    mutating func accepts(_ host: String, timestamp: Double?) -> Bool {
        guard let timestamp else { return true }
        if let newest = timestamps[host], timestamp < newest { return false }
        timestamps[host] = timestamp
        return true
    }

    static func content(_ status: HostStatus) -> HostStatus {
        var value = status
        value.ts = nil; value.stale_s = nil; value.framework?.stale_s = nil
        return value
    }
    mutating func isNew(_ host: String, _ status: HostStatus) -> Bool {
        let content = Self.content(status)
        if last[host] == content { return false }
        last[host] = content
        return true
    }
    mutating func forget(_ host: String) { last.removeValue(forKey: host) }
}

final class FeedFrames {
    let limit: Int
    private var partial = Data()

    init(limit: Int = 16 * 1_048_576) { self.limit = limit }

    func consume(_ chunk: Data, receive: (Data) -> Bool) -> Bool {
        var rest = chunk[...]
        while !rest.isEmpty {
            let end = rest.firstIndex(of: UInt8(ascii: "\n")) ?? rest.endIndex
            let fragment = rest[..<end]
            guard fragment.count <= limit - partial.count else { return false }
            if end == rest.endIndex {
                partial.append(fragment)
                break
            }
            if partial.isEmpty {
                if !fragment.isEmpty && !receive(fragment) { break }
            } else {
                partial.append(fragment)
                let frame = partial
                partial = Data()
                if !receive(frame) { break }
            }
            rest = rest[(end + 1)...]
        }
        return true
    }
}

final class FeedInput {
    private let source: DispatchSourceRead
    private let frames = FeedFrames()
    private var bytes = [UInt8](repeating: 0, count: 64 * 1024)
    private let receive: (Data) -> Void
    private let ended: (_ oversized: Bool) -> Void

    init?(_ output: FileHandle, queue: DispatchQueue, receive: @escaping (Data) -> Void,
          ended: @escaping (Bool) -> Void) {
        let fd = output.fileDescriptor
        guard fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK) == 0 else { return nil }
        self.receive = receive
        self.ended = ended
        source = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
        source.setCancelHandler { try? output.close() }
        source.setEventHandler { [weak self] in self?.readAvailable() }
        source.activate()
    }

    func cancel() { source.cancel() }

    func readAvailable(exited: Bool = false) {
        while !source.isCancelled {
            let count = read(Int32(source.handle), &bytes, bytes.count)
            if count < 0 && errno == EINTR { continue }
            if count < 0 && errno == EAGAIN && !exited { return }
            guard count > 0 else {
                cancel()
                return ended(false)
            }
            let valid = frames.consume(Data(bytes.prefix(count))) { line in
                receive(line)
                return !source.isCancelled
            }
            guard valid else {
                cancel()
                return ended(true)
            }
            if !exited { return }
        }
    }
}

private extension HostStatus {
    var isFeedDisconnect: Bool { reachable == false && units == nil }
}

enum FeedUpdate {
    case launch(Int)
    case down
    case line(FeedLine)

    var afterReconnect: FeedUpdate? {
        switch self {
        case .launch, .line(.beat): return nil
        case .line(.host(_, let status, _)):
            return status.isFeedDisconnect ? self : nil
        case .line(.final(var envelope)):
            envelope.data = nil
            return .line(.final(envelope))
        default: return self
        }
    }
}

final class FeedDelivery: @unchecked Sendable {
    private enum Key: Hashable {
        case launch, down, resync, final, invalid
        case snapshot(String), error(String), beat(String)
    }

    struct Epoch {
        fileprivate var revision = 0
        fileprivate var launch = 0
    }

    private let lock = NSLock()
    private var session = 0
    private var epoch = Epoch()
    private var sequence = 0
    private var scheduled = false
    private var pending: [Key: (Int, FeedUpdate)] = [:]

    func stop() {
        lock.withLock {
            session += 1
            epoch.revision += 1
            pending.removeAll()
        }
    }

    private func advanceLaunch() {
        epoch.launch += 1
        pending = pending.compactMapValues { order, update in
            update.afterReconnect.map { (order, $0) }
        }
    }

    func restart() -> Int {
        lock.withLock {
            session += 1
            advanceLaunch()
            return session
        }
    }

    func capture() -> Int { lock.withLock { session } }
    func current(_ update: FeedUpdate, from batch: Epoch) -> FeedUpdate? {
        lock.withLock {
            guard epoch.revision == batch.revision else { return nil }
            return epoch.launch == batch.launch ? update : update.afterReconnect
        }
    }

    func enqueue(_ update: FeedUpdate, session token: Int) -> Bool {
        lock.withLock {
            guard session == token else { return false }
            let key: Key
            switch update {
            case .launch:
                advanceLaunch()
                key = .launch
            case .down: key = .down
            case .line(.resync):
                epoch.revision += 1
                pending.removeAll()
                key = .resync
            case .line(.final): key = .final
            case .line(.invalid): key = .invalid
            case .line(.host(let id, let status, _)):
                pending.removeValue(forKey: .beat(id))
                key = status.isFeedDisconnect ? .error(id) : .snapshot(id)
            case .line(.hostError(let id, _, _)):
                pending.removeValue(forKey: .beat(id))
                key = .error(id)
            case .line(.beat(let id, _)): key = .beat(id)
            }
            sequence += 1
            pending[key] = (sequence, update)
            guard !scheduled else { return false }
            scheduled = true
            return true
        }
    }

    func take() -> (Epoch, [FeedUpdate]) {
        let (captured, batch) = lock.withLock {
            scheduled = false
            let batch = pending
            pending = [:]
            return (epoch, batch)
        }
        return (captured, batch.values.sorted { $0.0 < $1.0 }.map { $0.1 })
    }

    @MainActor func drain(onLine: Feed.Handler, onState: Feed.StateHandler, onInterval: @MainActor (Int) -> Void, onBatchEnd: @MainActor () -> Void) {
        let (epoch, updates) = take()
        var delivered = false
        for queued in updates {
            guard let update = current(queued, from: epoch) else { continue }
            switch update {
            case .launch(let value): onInterval(value)
            case .down: onState(false)
            case .line(let line):
                switch line {
                case .host, .hostError, .beat:
                    onState(true)
                    guard current(update, from: epoch) != nil else { continue }
                default: break
                }
                onLine(line)
                delivered = true
            }
        }
        if delivered { onBatchEnd() }
    }
}

final class Feed: @unchecked Sendable {
    typealias Handler = @MainActor (FeedLine) -> Void
    typealias StateHandler = @MainActor (_ up: Bool) -> Void

    private let path: String?
    private let fixtures: URL?
    private let onLine: Handler
    private let onState: StateHandler
    private let onBatchEnd: @MainActor () -> Void
    private let onInterval: @MainActor (Int) -> Void
    private let queue = DispatchQueue(label: "airship.feed")
    private let delivery = FeedDelivery()
    private var process: Process?
    private var stdin: FileHandle?
    private var reader: FeedInput?
    private var session = 0
    private var diff = FrameDiff()
    private var attempt = 0
    private var stopped = true
    private var generation = 0
    private(set) var interval = 5
    private var lastRestart: Date?
    private var pendingSwitch: DispatchWorkItem?
    private var mockHosts: [String] = []
    private var mockTimer: DispatchSourceTimer?

    init(path: String?, fixtures: URL?, onLine: @escaping Handler, onState: @escaping StateHandler, onInterval: @escaping @MainActor (Int) -> Void = { _ in }, onBatchEnd: @escaping @MainActor () -> Void = {}) {
        self.path = path
        self.fixtures = fixtures
        self.onLine = onLine
        self.onState = onState
        self.onInterval = onInterval
        self.onBatchEnd = onBatchEnd
    }

    func start(interval: Int) {
        let token = delivery.capture()
        queue.async {
            guard self.stopped else { return }
            self.session = token
            self.interval = interval
            self.stopped = false
            self.launch()
        }
    }

    func stop() {
        delivery.stop()
        queue.async {
            self.stopped = true
            self.generation += 1
            self.pendingSwitch?.cancel()
            self.mockTimer?.cancel()
            self.teardown()
        }
    }

    func restart() {
        let token = delivery.restart()
        queue.async {
            guard !self.stopped else { return }
            self.session = token
            self.attempt = 0
            self.relaunch()
        }
    }

    func refresh() {
        queue.async {
            guard !self.stopped else { return }
            if self.fixtures != nil { self.emitMockBeats(); return }
            guard let stdin = self.stdin else { self.attempt = 0; self.relaunch(); return }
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

    private func relaunch() {
        generation += 1
        teardown()
        mockTimer?.cancel()
        launch()
    }

    private func teardown() {
        reader?.cancel()
        reader = nil
        diff = FrameDiff()
        try? stdin?.close()
        stdin = nil
        process?.terminationHandler = nil
        if process?.isRunning == true { process?.terminate() }
        process = nil
    }

    private func launch() {
        deliver(.launch(interval))
        lastRestart = Date()
        if let fixtures { return playMock(fixtures) }
        guard let path else { return deliver(.down) }
        let gen = generation
        let p = Process()
        p.executableURL = URL(fileURLWithPath: path)
        p.arguments = ["status", "--host", "all", "--all", "--watch", "--interval", String(interval), "--json"]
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
        p.terminationHandler = { [weak self] _ in
            self?.queue.async { [weak self] in
                guard let self, self.generation == gen else { return }
                self.reader?.readAvailable(exited: true)
            }
        }
        do {
            try p.run()
            process = p
            stdin = inPipe.fileHandleForWriting
            reader = FeedInput(outPipe.fileHandleForReading, queue: queue, receive: { [weak self] line in
                self?.handle(line)
            }, ended: { [weak self] oversized in
                guard let self, self.generation == gen else { return }
                if oversized { self.deliver(.line(.invalid("status frame exceeds stream limit"))) }
                self.teardown()
                self.scheduleRestart(generation: gen)
            })
            if reader == nil {
                teardown()
                scheduleRestart(generation: gen)
            }
        } catch {
            NSLog("Airship: feed failed to start: \(error.localizedDescription)")
            scheduleRestart(generation: gen)
        }
    }

    private func scheduleRestart(generation gen: Int) {
        deliver(.down)
        let delay = Backoff.delay(attempt: attempt)
        attempt += 1
        queue.asyncAfter(deadline: .now() + delay) { [weak self] in
            guard let self, gen == self.generation, !self.stopped else { return }
            self.generation += 1
            self.launch()
        }
    }

    private func handle(_ line: Data) {
        let parsed = FeedParser.parse(line)
        switch parsed {
        case .invalid(let why):
            NSLog("Airship: feed decode error: \(why)")
            return
        case .host(let id, let status, let ts):
            guard diff.accepts(id, timestamp: ts) else { return }
            attempt = 0
            if !diff.isNew(id, status) { return deliver(.line(.beat(id: id, ts: ts))) }
        case .beat:
            attempt = 0
        case .hostError(let id, _, let ts):
            guard diff.accepts(id, timestamp: ts) else { return }
            diff.forget(id)
        case .resync:
            resynchronize()
            return
        case .final(let envelope):
            if ["resync_required", "cursor_expired"].contains(envelope.code ?? "") {
                resynchronize()
                return
            }
        }
        deliver(.line(parsed))
    }

    private func resynchronize() {
        generation += 1
        deliver(.line(.resync))
        teardown()
        scheduleRestart(generation: generation)
    }

    private func deliver(_ update: FeedUpdate) {
        guard delivery.enqueue(update, session: session) else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            delivery.drain(onLine: onLine, onState: onState, onInterval: onInterval, onBatchEnd: onBatchEnd)
        }
    }

    private func playMock(_ dir: URL) {
        let url = dir.appendingPathComponent("status.jsonl")
        guard let text = try? String(contentsOf: url, encoding: .utf8) else {
            NSLog("Airship: no fixture at \(url.path)")
            return deliver(.down)
        }
        mockHosts = []
        let gen = generation
        for raw in text.split(separator: "\n") where !raw.trimmingCharacters(in: .whitespaces).isEmpty {
            var line = Data(raw.utf8)
            if let v = try? JSONDecoder().decode(JSONValue.self, from: line),
               let d = try? JSONEncoder().encode(Fixtures.relativize(v)) { line = d }
            switch FeedParser.parse(line) {
            case .host(let id, _, _): if !mockHosts.contains(id) { mockHosts.append(id) }
            case .hostError(let id, _, _): mockHosts.removeAll { $0 == id }
            default: break
            }
            handle(line)
            guard generation == gen else { return }
        }
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + .seconds(interval), repeating: .seconds(interval))
        timer.setEventHandler { [weak self] in self?.emitMockBeats() }
        timer.resume()
        mockTimer = timer
    }

    private func emitMockBeats() {
        for id in mockHosts { deliver(.line(.beat(id: id, ts: Date().timeIntervalSince1970))) }
    }
}
