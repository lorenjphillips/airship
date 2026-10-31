import Foundation

struct TranscriptEvent: Codable, Equatable, Identifiable, Sendable {
    var id: String
    var ts: Double?
    var kind: String?
    var text: String?
    var truncated: Bool?
    var model: String?
    var tool: TranscriptTool?
    var attachments: [ChatAttachment]?
}
struct TranscriptTool: Codable, Equatable, Sendable {
    var call_id: String?
    var name: String?
    var category: String?
    var title: String?
    var status: String?
    var result: Result?
    struct Result: Codable, Equatable, Sendable {
        var text: String?
        var diff: String?
        var exit: Int?
    }
}
struct TranscriptPage: Decodable, Sendable {
    var session_id: String?
    var events: [TranscriptEvent]?
    var before: String?
    var cursor: String?
    var reason: String?

    var unavailableMessage: String? {
        switch reason {
        case "runtime_unsupported": return "Chat is unavailable for this runtime."
        case "session_unknown": return "The conversation session has not been identified yet."
        case "transcript_missing": return "The conversation transcript is not available yet."
        case .some: return "The conversation could not be loaded."
        case nil: return session_id == nil && (events ?? []).isEmpty ? "The conversation transcript is not available yet." : nil
        }
    }
}
enum TranscriptLine: Sendable {
    case page(TranscriptPage), event(TranscriptEvent), reset(String?), failure(Envelope), ended
}
enum TranscriptParser {
    private struct Frame: Decodable {
        var schema: String?
        var event: Event?
        struct Event: Decodable { var type: String?; var data: JSONValue? }
    }
    static func parse(_ data: Data) -> TranscriptLine? {
        if let final = try? JSONDecoder().decode(Envelope.self, from: data), final.ok != nil {
            guard final.schema == nil || final.schema == Schema.id else {
                return .failure(.local("version_skew", "The conversation stream uses an incompatible schema", hint: "Update the CLI and reconnect."))
            }
            if ["resync_required", "cursor_expired"].contains(final.code ?? "") { return .reset(nil) }
            if !final.succeeded { return .failure(final) }
            if final.data?["events"] != nil, let page = final.data(as: TranscriptPage.self) { return .page(page) }
            return nil
        }
        guard let frame = try? JSONDecoder().decode(Frame.self, from: data),
              frame.schema == nil || frame.schema == Schema.id else { return nil }
        switch frame.event?.type {
        case "transcript": return frame.event?.data?.decode(TranscriptEvent.self).map(TranscriptLine.event)
        case "resync_required": return .reset(nil)
        case "transcript_reset": return .reset(frame.event?.data?["session_id"]?.string)
        default: return nil
        }
    }
}

/// One CLI follower for the visible conversation. Owns no runtime files or host policy.
final class Transcript: @unchecked Sendable {
    typealias Handler = @MainActor ([TranscriptLine]) -> Void
    private let queue = DispatchQueue(label: "airship.transcript", qos: .utility)
    private let path: String
    private let target: TermTarget
    private let handler: Handler
    private var process: Process?
    private var input: FileHandle?
    private var output: FileHandle?
    private var buffer = Data()
    private var generation = 0
    private var stopped = true
    private var eofSeen = false
    private var exitedStatus: Int32?
    private var readingTail: Bool
    private var receivedPage = false
    private var reportedFailure = false
    private var initialDeadline: DispatchWorkItem?

    init(path: String, target: TermTarget, loadTail: Bool = false, onLines: @escaping Handler) {
        self.path = path; self.target = target; readingTail = loadTail; handler = onLines
    }
    deinit { teardown() }
    func start() {
        queue.async { [self] in
            guard stopped else { return }
            stopped = false
            launch()
        }
    }
    func stop() {
        queue.async { [self] in stopped = true; generation += 1; teardown() }
    }
    private func teardown() {
        initialDeadline?.cancel(); initialDeadline = nil
        output?.readabilityHandler = nil
        output = nil
        try? input?.close(); input = nil
        process?.terminationHandler = nil
        if let process, process.isRunning {
            process.terminate()
            // A misbehaving CLI must not survive a closed chat. No main-thread wait.
            queue.asyncAfter(deadline: .now() + 1) {
                if process.isRunning { kill(process.processIdentifier, SIGKILL) }
            }
        }
        process = nil; buffer.removeAll(keepingCapacity: false)
    }
    private func launch() {
        let gen = generation
        eofSeen = false; exitedStatus = nil; receivedPage = false; reportedFailure = false
        let p = Process(), stdin = Pipe(), stdout = Pipe()
        p.executableURL = URL(fileURLWithPath: path)
        let args = ["transcript", target.target, "--tail", "200"] + (readingTail ? [] : ["--follow"])
        p.arguments = CLIArgs.full(args, host: target.host)
        p.environment = CLIArgs.environment()
        p.standardInput = stdin; p.standardOutput = stdout; p.standardError = FileHandle.nullDevice
        stdout.fileHandleForReading.readabilityHandler = { [weak self] fh in
            let chunk = fh.availableData
            // Clear even a stale generation's handler: EOF otherwise spins the pipe monitor.
            if chunk.isEmpty {
                fh.readabilityHandler = nil
                guard let self else { return }
                self.queue.async {
                    guard gen == self.generation, !self.stopped else { return }
                    self.eofSeen = true; self.finishIfDrained(generation: gen)
                }
                return
            }
            guard let self else { fh.readabilityHandler = nil; return }
            self.queue.async {
                guard gen == self.generation, !self.stopped else { return }
                self.consume(chunk, generation: gen)
            }
        }
        p.terminationHandler = { [weak self] process in
            guard let self else { return }
            self.queue.async {
                guard gen == self.generation, !self.stopped else { return }
                self.exitedStatus = process.terminationStatus
                self.finishIfDrained(generation: gen)
            }
        }
        do {
            try p.run(); process = p
            if readingTail { try? stdin.fileHandleForWriting.close() }
            else { input = stdin.fileHandleForWriting }
            output = stdout.fileHandleForReading
            if readingTail {
                let deadline = DispatchWorkItem { [weak self] in
                    guard let self, gen == self.generation, !self.stopped else { return }
                    self.generation += 1; self.teardown()
                    self.deliver([.failure(.local("timeout", "Conversation read timed out", hint: "Check the host connection and reconnect."))], generation: gen)
                }
                initialDeadline = deadline
                queue.asyncAfter(deadline: .now() + 30, execute: deadline)
            }
        } catch {
            stdout.fileHandleForReading.readabilityHandler = nil
            deliver([.failure(.local("internal", error.localizedDescription, hint: "Check the CLI path and reconnect."))], generation: gen)
        }
    }
    /// Process exit can precede the last readability callback. Wait for both before releasing
    /// the stream, so a final reset/result immediately before EOF is never lost.
    private func finishIfDrained(generation gen: Int) {
        guard eofSeen, let status = exitedStatus else { return }
        if !buffer.isEmpty { consume(Data([10]), generation: gen) }
        let follow = readingTail && status == 0 && receivedPage && !reportedFailure
        let missingPage = readingTail && status == 0 && !receivedPage
        teardown()
        if follow {
            readingTail = false; generation += 1; launch(); return
        }
        if missingPage && !reportedFailure { deliver([.failure(.local("internal", "Could not read the conversation", hint: "Reconnect or use Terminal to continue."))], generation: gen) }
        if status != 0 && !reportedFailure { deliver([.failure(.local("internal", "Conversation stream exited (\(status))", hint: "Check the host connection and reconnect."))], generation: gen) }
        deliver([.ended], generation: gen)
    }
    private func consume(_ data: Data, generation: Int) {
        buffer.append(data)
        var lines: [TranscriptLine] = []
        while let newline = buffer.firstIndex(of: 10) {
            let line = Data(buffer[..<newline]); buffer.removeSubrange(...newline)
            if let parsed = TranscriptParser.parse(line) {
                if case .page = parsed { receivedPage = true }
                if case .failure = parsed { reportedFailure = true }
                lines.append(parsed)
            }
        }
        // Contract records are bounded; discard malformed unbounded lines.
        let limit = readingTail ? 64 * 1_048_576 : 1_048_576
        if buffer.count > limit { buffer.removeAll() }
        if !lines.isEmpty { deliver(lines, generation: generation) }
    }
    private func deliver(_ lines: [TranscriptLine], generation gen: Int) {
        let callback = handler
        DispatchQueue.main.async { MainActor.assumeIsolated { callback(lines) } }
    }
}
