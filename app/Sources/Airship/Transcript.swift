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
    var unit_id: String?
    var launch_id: String?
    var conversation_revision: UInt64?
    var session_id: String?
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
    var unit_id: String?
    var launch_id: String?
    var conversation_revision: UInt64?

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

private extension KeyedDecodingContainer {
    func transcriptValue<T: Decodable>(_ type: T.Type, forKey key: Key) throws -> T? {
        guard contains(key), try !decodeNil(forKey: key) else { return nil }
        return try decode(type, forKey: key)
    }
}

extension TranscriptEvent {
    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        id = try values.decode(String.self, forKey: .id)
        guard !id.isEmpty else { throw DecodingError.dataCorruptedError(forKey: .id, in: values, debugDescription: "Missing transcript event identity") }
        ts = try values.transcriptValue(Double.self, forKey: .ts)
        kind = try values.transcriptValue(String.self, forKey: .kind)
        text = try values.transcriptValue(String.self, forKey: .text)
        truncated = try values.transcriptValue(Bool.self, forKey: .truncated)
        model = try values.transcriptValue(String.self, forKey: .model)
        tool = try values.transcriptValue(TranscriptTool.self, forKey: .tool)
        attachments = try values.transcriptValue([ChatAttachment].self, forKey: .attachments)
        unit_id = try values.transcriptValue(String.self, forKey: .unit_id)
        launch_id = try values.transcriptValue(String.self, forKey: .launch_id)
        conversation_revision = try values.transcriptValue(UInt64.self, forKey: .conversation_revision)
        session_id = try values.transcriptValue(String.self, forKey: .session_id)
    }
}

extension TranscriptPage {
    private enum CodingKeys: String, CodingKey { case session_id, events, before, cursor, reason, unit_id, launch_id, conversation_revision }
    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        session_id = try values.transcriptValue(String.self, forKey: .session_id)
        events = try values.transcriptValue([TranscriptEvent].self, forKey: .events)
        before = try values.transcriptValue(String.self, forKey: .before)
        cursor = try values.transcriptValue(String.self, forKey: .cursor)
        reason = try values.transcriptValue(String.self, forKey: .reason)
        unit_id = try values.transcriptValue(String.self, forKey: .unit_id)
        launch_id = try values.transcriptValue(String.self, forKey: .launch_id)
        conversation_revision = try values.transcriptValue(UInt64.self, forKey: .conversation_revision)
    }
}

extension TranscriptTool {
    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        call_id = try values.transcriptValue(String.self, forKey: .call_id)
        name = try values.transcriptValue(String.self, forKey: .name)
        category = try values.transcriptValue(String.self, forKey: .category)
        title = try values.transcriptValue(String.self, forKey: .title)
        status = try values.transcriptValue(String.self, forKey: .status)
        result = try values.transcriptValue(Result.self, forKey: .result)
    }
}

extension TranscriptTool.Result {
    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        text = try values.transcriptValue(String.self, forKey: .text)
        diff = try values.transcriptValue(String.self, forKey: .diff)
        exit = try values.transcriptValue(Int.self, forKey: .exit)
    }
}
enum TranscriptLine: Sendable {
    case page(TranscriptPage), event(TranscriptEvent), reset(TranscriptPage?), failure(Envelope), ended
}
enum TranscriptParser {
    private struct Frame: Decodable {
        var schema: JSONValue?
        var ok: JSONValue?
        var event: Event?
        struct Event: Decodable { var type: String?; var data: JSONValue? }
    }
    static func parse(_ data: Data) -> TranscriptLine? {
        guard let frame = try? JSONDecoder().decode(Frame.self, from: data) else { return .failure(lostRecord()) }
        guard frame.schema == nil || frame.schema == .null || frame.schema?.string == Schema.id else {
            return .failure(lostRecord("version_skew", message: "The conversation stream uses an incompatible schema", hint: "Update the CLI and reconnect to reload history."))
        }
        if frame.ok != nil {
            guard let final = try? JSONDecoder().decode(Envelope.self, from: data), final.ok != nil else { return .failure(lostRecord()) }
            if ["resync_required", "cursor_expired"].contains(final.code ?? "") {
                var failure = final
                var details = failure.error?.details?.object ?? [:]; details["resync"] = .bool(true)
                failure.error?.details = .object(details)
                return .failure(failure)
            }
            if !final.succeeded { return .failure(final) }
            if final.data?["events"] != nil {
                guard let page = final.data(as: TranscriptPage.self) else { return .failure(lostRecord()) }
                return .page(page)
            }
            return nil
        }
        guard let type = frame.event?.type, !type.isEmpty else { return .failure(lostRecord()) }
        switch type {
        case "transcript":
            guard let event = frame.event?.data?.decode(TranscriptEvent.self) else { return .failure(lostRecord()) }
            return .event(event)
        case "resync_required": return .failure(lostRecord("resync_required", message: "Conversation history needs to be reloaded"))
        case "transcript_reset":
            guard let page = frame.event?.data?.decode(TranscriptPage.self) else { return .failure(lostRecord()) }
            return .reset(page)
        default: return nil
        }
    }
    static func lostRecord(_ code: String = "internal", message: String = "Conversation stream lost a record", hint: String = "Reconnect to reload native history. If this repeats, update the CLI or use Terminal. No input was retried.") -> Envelope {
        var failure = Envelope.local(code, message, hint: hint)
        failure.error?.details = .object(["resync": .bool(true)])
        return failure
    }
}

/// One CLI follower for the visible conversation. Owns no runtime files or host policy.
final class Transcript: @unchecked Sendable {
    typealias Handler = @MainActor ([TranscriptLine]) -> Void
    private let queue = DispatchQueue(label: "airship.transcript", qos: .utility)
    private let path: String
    private let target: TermTarget
    private let selector: String
    private let handler: Handler
    private let prepare: @Sendable ([TranscriptEvent]) -> Void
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
    private var pendingLines: [TranscriptLine] = []
    private var pendingBytes = 0
    private var delivery: DispatchWorkItem?
    private var deliveryID: UUID?
    private var deliveringEvents = 0
    private var deliveringBytes = 0

    init(path: String, target: TermTarget, selector: String? = nil, loadTail: Bool = false,
         prepare: @escaping @Sendable ([TranscriptEvent]) -> Void = { ChatPreparation.shared.prepare($0) },
         onLines: @escaping Handler) {
        self.path = path; self.target = target; self.selector = selector ?? target.target; readingTail = loadTail; handler = onLines
        self.prepare = prepare
    }
    deinit { delivery?.cancel(); teardown() }
    func start() {
        queue.async { [self] in
            guard stopped else { return }
            stopped = false
            launch()
        }
    }
    func stop() {
        queue.async { [self] in stopped = true; generation += 1; pendingLines = []; pendingBytes = 0; cancelDelivery(); teardown() }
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
        let args = ["transcript", selector, "--tail", "200"] + (readingTail ? [] : ["--follow"])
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
            self.queue.sync {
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
        guard !stopped else { return }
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
        var bytes = 0
        let limit = readingTail ? 64 * 1_048_576 : 1_048_576
        while let newline = buffer.firstIndex(of: 10) {
            guard buffer.distance(from: buffer.startIndex, to: newline) <= limit else {
                failRecordLimit(generation: generation); return
            }
            let line = Data(buffer[..<newline]); buffer.removeSubrange(...newline)
            if let parsed = TranscriptParser.parse(line) {
                if case .page(let page) = parsed { receivedPage = true; prepare(page.events ?? []) }
                if case .event(let event) = parsed { prepare([event]) }
                if case .failure = parsed {
                    reportedFailure = true; stopped = true; self.generation += 1; teardown()
                    deliver(lines + [parsed, .ended], generation: generation, bytes: bytes + line.count)
                    return
                }
                lines.append(parsed)
                bytes += line.count
            }
        }
        guard buffer.count <= limit else { failRecordLimit(generation: generation); return }
        if !lines.isEmpty { deliver(lines, generation: generation, bytes: bytes) }
    }
    private func failRecordLimit(generation gen: Int) {
        reportedFailure = true; stopped = true; generation += 1; teardown()
        deliver([.failure(TranscriptParser.lostRecord("store_busy", message: "Conversation record exceeded the display limit")), .ended], generation: gen)
    }
    private func deliver(_ lines: [TranscriptLine], generation gen: Int, bytes: Int = 1024) {
        pendingLines += lines; pendingBytes += bytes
        if pendingLines.count + deliveringEvents > ChatDeliveryLimit.events || pendingBytes + deliveringBytes > ChatDeliveryLimit.bytes {
            generation += 1; stopped = true; teardown()
            cancelDelivery()
            var failure = Envelope.local("store_busy", "Conversation display fell behind", hint: "Reconnect to load the latest native conversation. No input was retried.")
            failure.error?.details = .object(["resync": .bool(true)])
            pendingLines = [.failure(failure), .ended]; pendingBytes = 1024
        }
        scheduleDelivery()
    }
    private func cancelDelivery() {
        delivery?.cancel(); delivery = nil; deliveryID = nil
        deliveringEvents = 0; deliveringBytes = 0
    }
    private func scheduleDelivery() {
        guard deliveryID == nil, !pendingLines.isEmpty else { return }
        let id = UUID(), batch = pendingLines
        deliveringEvents = batch.count; deliveringBytes = pendingBytes
        pendingLines = []; pendingBytes = 0; deliveryID = id
        let callback = handler
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            MainActor.assumeIsolated { callback(batch) }
            self.queue.async {
                guard self.deliveryID == id else { return }
                self.delivery = nil; self.deliveryID = nil
                self.deliveringEvents = 0; self.deliveringBytes = 0
                self.scheduleDelivery()
            }
        }
        delivery = work
        DispatchQueue.main.async(execute: work)
    }
}

enum ChatDeliveryLimit {
    static let events = 400
    static let bytes = 8 * 1_048_576
}
