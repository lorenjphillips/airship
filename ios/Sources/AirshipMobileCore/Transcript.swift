import Foundation

public enum ToolValue: Codable, Equatable, Sendable {
    case null, bool(Bool), number(Decimal), string(String), array([Self]), object([String: Self])

    public init(from decoder: Decoder) throws {
        let value = try decoder.singleValueContainer()
        guard decoder.codingPath.count < 32 else {
            throw DecodingError.dataCorruptedError(in: value, debugDescription: "Tool input too deep")
        }
        if value.decodeNil() { self = .null }
        else if let flag = try? value.decode(Bool.self) { self = .bool(flag) }
        else if let number = try? value.decode(Decimal.self) { self = .number(number) }
        else if let text = try? value.decode(String.self) { self = .string(text) }
        else if let array = try? value.decode([Self].self) { self = .array(array) }
        else { self = .object(try value.decode([String: Self].self)) }
    }

    public func encode(to encoder: Encoder) throws {
        var value = encoder.singleValueContainer()
        switch self {
        case .null: try value.encodeNil()
        case .bool(let flag): try value.encode(flag)
        case .number(let number): try value.encode(number)
        case .string(let text): try value.encode(text)
        case .array(let array): try value.encode(array)
        case .object(let object): try value.encode(object)
        }
    }

    fileprivate var bytes: Int {
        switch self {
        case .string(let text): 32 + text.utf8.count
        case .array(let array): array.reduce(32) { $0 + $1.bytes }
        case .object(let object): object.reduce(32) { $0 + 32 + $1.key.utf8.count + $1.value.bytes }
        default: 32
        }
    }
}

public struct TranscriptTool: Codable, Equatable, Sendable {
    public struct Result: Codable, Equatable, Sendable {
        public var text: String?
        public var diff: String?
        public var exit: Int?
    }

    public var call_id: String?
    public var name: String?
    public var category: String?
    public var title: String?
    public var input: ToolValue?
    public var status: String?
    public var result: Result?
}

public struct TranscriptEvent: Codable, Equatable, Identifiable, Sendable {
    public let id: String
    public var ts: Double?
    public var kind: String?
    public var text: String?
    public var truncated: Bool?
    public var model: String?
    public var tool: TranscriptTool?
    public var attachments: [ToolValue]?
    public var unit_id: String?
    public var launch_id: String?
    public var conversation_revision: UInt64?
    public var session_id: String?

    var bytes: Int {
        let fields = [id, kind, text, model, unit_id, launch_id, session_id, tool?.call_id, tool?.name,
                      tool?.category, tool?.title, tool?.status, tool?.result?.text, tool?.result?.diff]
        let payload = (attachments ?? []).reduce(tool?.input?.bytes ?? 0) { $0 + $1.bytes }
        return fields.reduce(512 + payload) { $0 + ($1?.utf8.count ?? 0) }
    }
}

struct TranscriptPage: Codable, Sendable {
    let host: String
    let unit: String
    var unit_id: String?
    var launch_id: String?
    var conversation_revision: UInt64?
    var session_id: String?
    var runtime: String?
    var events: [TranscriptEvent]
    var before: String?
    var cursor: String?
    var reset: Bool?
    var reason: String?
}

struct TranscriptBinding: Equatable, Sendable {
    let target: UnitReference
    let launch: String?
    let revision: UInt64?
    let session: String?
    let runtime: String?

    init(_ target: UnitReference, _ status: UnitStatus) {
        self.target = target
        launch = status.launch_id
        revision = status.conversation_revision
        session = status.session_id
        runtime = status.runtime
    }

    func validate(_ page: TranscriptPage, read: TranscriptRead, session requested: String?) throws {
        func agrees<T: Equatable>(_ expected: T?, _ actual: T?) -> Bool {
            expected == nil || actual == nil || expected == actual
        }
        let invalid = MobileError(.invalidResponse, "Transcript belongs to a different conversation.")
        guard page.host == target.host, target.matchesResponse(unit: page.unit, host: page.host, allowName: true),
              agrees(target.unitID, page.unit_id), agrees(launch, page.launch_id),
              agrees(revision, page.conversation_revision), agrees(runtime, page.runtime),
              agrees(session, page.session_id), requested == nil || requested == page.session_id,
              page.session_id != nil || (page.reason != nil && page.events.isEmpty) else { throw invalid }
        switch read {
        case .tail, .after:
            guard target.unitID == nil || target.unitID == page.unit_id,
                  launch == nil || launch == page.launch_id, revision == nil || revision == page.conversation_revision else {
                throw invalid
            }
        case .before, .around, .full: break
        }
        for event in page.events {
            guard !event.id.isEmpty, event.id.utf8.count <= 512,
                  agrees(page.unit_id ?? target.unitID, event.unit_id),
                  agrees(page.launch_id ?? launch, event.launch_id),
                  agrees(page.conversation_revision ?? revision, event.conversation_revision),
                  agrees(page.session_id, event.session_id) else { throw invalid }
        }
    }
}
