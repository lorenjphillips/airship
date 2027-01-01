import Foundation

struct TranscriptEvent: Codable, Equatable, Identifiable, Sendable {
    var id: String
    var ts: Double?
    var kind: String?
    var text: String? { didSet { prepared = nil } }
    var truncated: Bool?
    var model: String?
    var tool: TranscriptTool?
    var update_only: Bool?
    var attachments: [ChatAttachment]?
    var unit_id: String?
    var launch_id: String?
    var conversation_revision: UInt64?
    var session_id: String?
    var turn_output_tokens: Int?
    var prepared: PreparedMarkdown?
    private enum CodingKeys: String, CodingKey {
        case id, ts, kind, text, truncated, model, tool, update_only, attachments, unit_id, launch_id, conversation_revision, session_id
    }
}
extension TranscriptEvent {
    static func == (left: Self, right: Self) -> Bool {
        left.id == right.id && left.ts == right.ts && left.kind == right.kind && left.text == right.text
            && left.truncated == right.truncated && left.model == right.model && left.tool == right.tool
            && left.attachments == right.attachments
    }
}
struct TranscriptTool: Codable, Equatable, Sendable {
    var call_id: String?
    var name: String?
    var category: String?
    var title: String?
    var status: String?
    var progress: TranscriptProgress?
    var input: Input?
    var result: Result?
    func statusLabel(live: Bool) -> String {
        switch state(live: live) {
        case "running": return "Running"
        case "interrupted": return "Interrupted"
        case "unconfirmed": return "Unconfirmed"
        case "stopped": return "Stopped"
        case "error": return "Failed"
        case "ok": return "Done"
        default: return "Tool"
        }
    }

    var glyph: String {
        switch category {
        case "shell": return "terminal"
        case "edit": return "pencil.line"
        case "read": return "doc.text"
        case "search": return "magnifyingglass"
        case "web": return "globe"
        case "task": return "arrow.triangle.branch"
        case "plan": return "list.bullet"
        default: return "wrench"
        }
    }

    struct Input: Codable, Equatable, Sendable {
        private enum Argument: Codable {
            case integer(Int128), number(Double), bool(Bool), string(String), null
            case array([Argument]), object([String: Argument])

            init(from decoder: Decoder) throws {
                let value = try decoder.singleValueContainer()
                if value.decodeNil() { self = .null }
                else if let flag = try? value.decode(Bool.self) { self = .bool(flag) }
                else if let integer = try? value.decode(Int128.self) { self = .integer(integer) }
                else if let number = try? value.decode(Double.self) { self = .number(number) }
                else if let text = try? value.decode(String.self) { self = .string(text) }
                else if let array = try? value.decode([Argument].self) { self = .array(array) }
                else { self = .object(try value.decode([String: Argument].self)) }
            }

            func encode(to encoder: Encoder) throws {
                var value = encoder.singleValueContainer()
                switch self {
                case .integer(let integer): try value.encode(integer)
                case .number(let number): try value.encode(number)
                case .bool(let flag): try value.encode(flag)
                case .string(let text): try value.encode(text)
                case .null: try value.encodeNil()
                case .array(let array): try value.encode(array)
                case .object(let object): try value.encode(object)
                }
            }
        }

        let text: String
        let preview: Bool
        var label: String { preview ? "Arguments (preview)" : "Arguments" }

        init(from decoder: Decoder) throws {
            let value = try Argument(from: decoder)
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
            let data: Data
            if case .object(let fields) = value, fields.count == 1, case .string(let supplied) = fields["preview"] {
                preview = true
                data = Data(supplied.utf8)
            } else {
                data = try encoder.encode(value)
                preview = data.count > 8000
            }
            var prefix = data.prefix(8000)
            while String(data: prefix, encoding: .utf8) == nil { prefix = prefix.dropLast() }
            text = String(decoding: prefix, as: UTF8.self)
        }

        func encode(to encoder: Encoder) throws {
            if preview {
                try Argument.object(["preview": .string(text)]).encode(to: encoder)
            } else {
                try JSONDecoder().decode(Argument.self, from: Data(text.utf8)).encode(to: encoder)
            }
        }
    }

    struct Result: Codable, Equatable, Sendable {
        var text: String?
        var diff: String?
        var exit: Int?
    }
}
struct TranscriptProgress: Codable, Equatable, Sendable {
    var steps: Int?
    var latest: String?
    var status: String?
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
    var turn_output_tokens: Int?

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
        update_only = try values.transcriptValue(Bool.self, forKey: .update_only)
        attachments = try values.transcriptValue([ChatAttachment].self, forKey: .attachments)
        unit_id = try values.transcriptValue(String.self, forKey: .unit_id)
        launch_id = try values.transcriptValue(String.self, forKey: .launch_id)
        conversation_revision = try values.transcriptValue(UInt64.self, forKey: .conversation_revision)
        session_id = try values.transcriptValue(String.self, forKey: .session_id)
    }
}

extension TranscriptPage {
    private enum CodingKeys: String, CodingKey { case session_id, events, before, cursor, reason, unit_id, launch_id, conversation_revision, turn_output_tokens }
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
        turn_output_tokens = try? values.decode(Int.self, forKey: .turn_output_tokens)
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
        progress = try? values.decode(TranscriptProgress.self, forKey: .progress)
        input = try? values.decode(Input.self, forKey: .input)
        result = try values.transcriptValue(Result.self, forKey: .result)
    }
}

extension TranscriptProgress {
    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        steps = try? values.decode(Int.self, forKey: .steps)
        latest = try? values.decode(String.self, forKey: .latest)
        status = try? values.decode(String.self, forKey: .status)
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
    private struct Line: Decodable {
        var schemaValid = true
        var final = false
        var page: TranscriptPage?
        var kind: String?
        var event: TranscriptEvent?
        var reset: TranscriptPage?
        private enum Keys: String, CodingKey { case schema, ok, data, event }
        private enum EventKeys: String, CodingKey { case type, data, turn_output_tokens }
        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: Keys.self)
            if values.contains(.schema), try !values.decodeNil(forKey: .schema) {
                schemaValid = (try? values.decode(String.self, forKey: .schema)) == Schema.id
            }
            if values.contains(.ok), try !values.decodeNil(forKey: .ok) {
                final = true
                if (try? values.decode(Bool.self, forKey: .ok)) == true, values.contains(.data), try !values.decodeNil(forKey: .data) {
                    page = try? values.decode(TranscriptPage.self, forKey: .data)
                }
                return
            }
            guard values.contains(.event), try !values.decodeNil(forKey: .event) else { return }
            let body = try values.nestedContainer(keyedBy: EventKeys.self, forKey: .event)
            kind = try body.decodeIfPresent(String.self, forKey: .type)
            switch kind {
            case "transcript":
                event = try? body.decode(TranscriptEvent.self, forKey: .data)
                event?.turn_output_tokens = try? body.decode(Int.self, forKey: .turn_output_tokens)
            case "transcript_reset": reset = try? body.decode(TranscriptPage.self, forKey: .data)
            default: break
            }
        }
    }
    static func parse(_ data: Data) -> TranscriptLine? {
        guard let line = try? JSONDecoder().decode(Line.self, from: data) else { return .failure(lostRecord()) }
        guard line.schemaValid else {
            return .failure(lostRecord("version_skew", message: "The conversation stream uses an incompatible schema", hint: "Update the CLI and reconnect to reload history."))
        }
        if line.final {
            if let page = line.page, page.events != nil { return .page(page) }
            return envelope(data)
        }
        guard let type = line.kind, !type.isEmpty else { return .failure(lostRecord()) }
        switch type {
        case "transcript":
            guard let event = line.event else { return .failure(lostRecord()) }
            return .event(event)
        case "resync_required": return .failure(lostRecord("resync_required", message: "Conversation history needs to be reloaded"))
        case "transcript_reset":
            guard let page = line.reset else { return .failure(lostRecord()) }
            return .reset(page)
        default: return nil
        }
    }
    private static func envelope(_ data: Data) -> TranscriptLine? {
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
    static func lostRecord(_ code: String = "internal", message: String = "Conversation stream lost a record", hint: String = "Reconnect to reload native history. If this repeats, update the CLI or use Terminal. No input was retried.") -> Envelope {
        var failure = Envelope.local(code, message, hint: hint)
        failure.error?.details = .object(["resync": .bool(true)])
        return failure
    }
}

final class Transcript: @unchecked Sendable {
    typealias Handler = @MainActor ([TranscriptLine]) -> Void
    private let queue = DispatchQueue(label: "airship.transcript", qos: .utility)
    private let path: String
    private let target: TermTarget
    private let selector: String
    private let handler: Handler
    private let prepareEvents: @Sendable ([TranscriptEvent]) -> [TranscriptEvent]
    private var process: Process?
    private var input: FileHandle?
    private var output: FileHandle?
    private var buffer = Data()
    private var scanned = 0
    private var generation = 0
    private var stopped = true
    private var eofSeen = false
    private var exitedStatus: Int32?
    private let tail: Int
    private let awaitsPage: Bool
    private let initialTimeout: DispatchTimeInterval
    private var receivedPage = false
    private var reportedFailure = false
    private var initialDeadline: DispatchWorkItem?
    private var pendingLines: [TranscriptLine] = []
    private var pendingBytes = 0
    private var delivery: DispatchWorkItem?
    private var deliveryID: UUID?
    private var deliveringEvents = 0
    private var deliveringBytes = 0

    init(path: String, target: TermTarget, selector: String? = nil, loadTail: Bool = false, tail: Int = 200,
         initialTimeout: DispatchTimeInterval = .seconds(30),
         prepare: @escaping @Sendable ([TranscriptEvent]) -> [TranscriptEvent] = { ChatPreparation.shared.prepare($0) },
         onLines: @escaping Handler) {
        self.path = path; self.target = target; self.selector = selector ?? target.target; awaitsPage = loadTail; handler = onLines
        self.initialTimeout = initialTimeout
        prepareEvents = prepare; self.tail = tail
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
            queue.asyncAfter(deadline: .now() + 1) {
                if process.isRunning { kill(process.processIdentifier, SIGKILL) }
            }
        }
        process = nil; buffer.removeAll(keepingCapacity: false); scanned = 0
    }
    private func launch() {
        let gen = generation
        eofSeen = false; exitedStatus = nil; receivedPage = false; reportedFailure = false
        let p = Process(), stdin = Pipe(), stdout = Pipe()
        p.executableURL = URL(fileURLWithPath: path)
        p.arguments = CLIArgs.full(["transcript", selector, "--tail", String(tail), "--follow"], host: target.host)
        p.environment = CLIArgs.environment()
        p.standardInput = stdin; p.standardOutput = stdout; p.standardError = FileHandle.nullDevice
        stdout.fileHandleForReading.readabilityHandler = { [weak self] fh in
            let chunk = fh.availableData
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
            input = stdin.fileHandleForWriting
            output = stdout.fileHandleForReading
            if awaitsPage {
                let deadline = DispatchWorkItem { [weak self] in
                    guard let self, gen == self.generation, !self.stopped else { return }
                    self.failStartup(.local("timeout", "Conversation read timed out", hint: "Check the host connection and reconnect."), generation: gen)
                }
                initialDeadline = deadline
                queue.asyncAfter(deadline: .now() + initialTimeout, execute: deadline)
            }
        } catch {
            stdout.fileHandleForReading.readabilityHandler = nil
            failStartup(.local("internal", error.localizedDescription, hint: "Check the CLI path and reconnect."), generation: gen)
        }
    }
    private func failStartup(_ error: Envelope, generation gen: Int) {
        stopped = true; generation += 1; teardown()
        deliver([.failure(error), .ended], generation: gen)
    }
    private func finishIfDrained(generation gen: Int) {
        guard eofSeen, let status = exitedStatus else { return }
        if !buffer.isEmpty { consume(Data([10]), generation: gen) }
        guard !stopped else { return }
        let missingPage = awaitsPage && status == 0 && !receivedPage
        teardown()
        if missingPage && !reportedFailure { deliver([.failure(.local("internal", "Could not read the conversation", hint: "Reconnect or use Terminal to continue."))], generation: gen) }
        if status != 0 && !reportedFailure { deliver([.failure(.local("internal", "Conversation stream exited (\(status))", hint: "Check the host connection and reconnect."))], generation: gen) }
        deliver([.ended], generation: gen)
    }
    private func consume(_ data: Data, generation: Int) {
        buffer.append(data)
        var lines: [TranscriptLine] = []
        var bytes = 0
        let limit = awaitsPage && !receivedPage ? 64 * 1_048_576 : 1_048_576
        while let newline = buffer.dropFirst(scanned).firstIndex(of: 10) {
            guard buffer.distance(from: buffer.startIndex, to: newline) <= limit else {
                failRecordLimit(generation: generation); return
            }
            let line = Data(buffer[..<newline]); buffer.removeSubrange(...newline); scanned = 0
            if let parsed = TranscriptParser.parse(line) {
                switch parsed {
                case .page(var page):
                    receivedPage = true; initialDeadline?.cancel(); initialDeadline = nil
                    page.events = page.events.map(prepareEvents)
                    lines.append(.page(page))
                case .failure:
                    reportedFailure = true; stopped = true; self.generation += 1; teardown()
                    deliver(lines + [parsed, .ended], generation: generation, bytes: bytes + line.count)
                    return
                default: lines.append(parsed)
                }
                bytes += line.count
            }
        }
        scanned = buffer.count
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
            pendingLines = [.reset(nil)]; pendingBytes = 1024
        }
        scheduleDelivery()
    }
    private func cancelDelivery() {
        delivery?.cancel(); delivery = nil; deliveryID = nil
        deliveringEvents = 0; deliveringBytes = 0
    }
    private func scheduleDelivery() {
        guard deliveryID == nil, !pendingLines.isEmpty else { return }
        let id = UUID()
        deliveryID = id
        let work = DispatchWorkItem { [weak self] in
            guard let self, self.deliveryID == id else { return }
            let batch = self.pendingLines
            self.deliveringEvents = batch.count; self.deliveringBytes = self.pendingBytes
            self.pendingLines = []; self.pendingBytes = 0
            let callback = self.handler
            let delivery = DispatchWorkItem { [weak self] in
                guard let self else { return }
                MainActor.assumeIsolated { callback(batch) }
                self.queue.async {
                    guard self.deliveryID == id else { return }
                    self.delivery = nil; self.deliveryID = nil
                    self.deliveringEvents = 0; self.deliveringBytes = 0
                    self.scheduleDelivery()
                }
            }
            self.delivery = delivery
            DispatchQueue.main.async(execute: delivery)
        }
        delivery = work
        if pendingLines.contains(where: {
            switch $0 {
            case .page, .reset: true
            default: false
            }
        }) { queue.async(execute: work) }
        else { queue.asyncAfter(deadline: .now() + .milliseconds(16), execute: work) }
    }
}

enum ChatDeliveryLimit {
    static let events = 400
    static let bytes = 8 * 1_048_576
}
