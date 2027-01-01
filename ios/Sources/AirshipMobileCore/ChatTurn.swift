import Foundation

public struct ChatTurn: Identifiable, Equatable, Sendable {
    public enum Kind: Equatable, Sendable {
        case human, agent, thinking, notice, tool(ChatTool), unknown(String?)
    }

    public let id: String
    public let kind: Kind
    public let copyText: String
    public let isTruncated: Bool
    public let blocks: [ChatBlock]
    public let preview: AttributedString?

    public init(_ event: TranscriptEvent, whole: Bool = false) {
        id = event.id
        copyText = event.text ?? ""
        isTruncated = event.truncated == true
        switch event.kind {
        case "user": kind = .human
        case "assistant": kind = .agent
        case "thinking": kind = .thinking
        case "notice": kind = .notice
        case "tool": kind = .tool(ChatTool(event.tool, whole: whole))
        default: kind = .unknown(event.kind)
        }

        switch kind {
        case .agent, .thinking:
            blocks = ChatMarkdown.prepare(copyText, event: id)
        case .notice where copyText.isEmpty:
            blocks = [ChatBlock(event: id, line: 0, content: .literal("Session updated"))]
        case .unknown where copyText.isEmpty:
            blocks = [ChatBlock(event: id, line: 0, content: .literal("Unknown event"))]
        default:
            blocks = copyText.isEmpty ? [] : [ChatBlock(event: id, line: 0, content: .literal(copyText))]
        }
        preview = kind == .thinking && ProgressNote.folds(copyText) ? ProgressNote.preview(blocks) : nil
    }
}

public struct ChatTool: Equatable, Sendable {
    public enum Phase: Sendable { case request, result, error, interrupted, unknown }

    public let title: String
    public let name: String?
    public let phase: Phase
    public let status: String?
    public let input: ChatCode?
    public let output: ChatCode?
    public let exit: Int?
    public let diff: ChatCode?

    init(_ tool: TranscriptTool?, whole: Bool = false) {
        name = tool?.name
        title = Self.title(tool)
        phase = Self.phase(tool)
        status = tool?.status
        func excerpt(_ text: String?, language: String? = nil) -> ChatCode? {
            guard let text, !text.isEmpty else { return nil }
            return ChatCode(text, language: language, shortened: !whole)
        }
        output = excerpt(tool?.result?.text)
        exit = tool?.result?.exit
        diff = excerpt(tool?.result?.diff, language: "diff")
        switch tool?.input {
        case .string(let text): input = excerpt(text)
        case .some(let value):
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
            input = excerpt((try? encoder.encode(value)).map { String(decoding: $0, as: UTF8.self) })
        case nil: input = nil
        }
    }

    static func title(_ tool: TranscriptTool?) -> String {
        [tool?.title, tool?.name].compactMap { $0 }.first { !$0.allSatisfy(\.isWhitespace) } ?? "Tool call"
    }

    static func phase(_ tool: TranscriptTool?) -> Phase {
        let status = tool?.status, exit = tool?.result?.exit
        if status == "interrupted" { return .interrupted }
        if status == "error" || (exit ?? 0) != 0 { return .error }
        if status == "running" { return .request }
        return status == "ok" || (status == nil && (tool?.result?.text != nil || exit != nil)) ? .result : .unknown
    }
}

public struct ChatBlock: Identifiable, Equatable, Sendable {
    public struct ID: Hashable, Sendable {
        public let event: String
        public let line: Int
    }

    public enum Alignment: Sendable { case leading, center, trailing }

    public enum Content: Equatable, Sendable {
        case literal(String)
        case paragraph(AttributedString)
        case heading(level: Int, text: AttributedString)
        case listItem(depth: Int, marker: String, text: AttributedString)
        case quote(depth: Int, text: AttributedString)
        case table(header: [AttributedString], alignment: [Alignment], rows: [[AttributedString]])
        case code(ChatCode)
    }

    public let id: ID
    public let content: Content

    init(event: String, line: Int, content: Content) {
        id = ID(event: event, line: line)
        self.content = content
    }
}

public struct ChatCode: Equatable, Sendable {
    public struct DiffLine: Equatable, Sendable {
        public enum Tone: Sendable { case header, hunk, addition, deletion, context }
        public let tone: Tone
        public let text: String

        init(_ line: Substring) {
            text = String(line)
            if line.hasPrefix("--- ") || line.hasPrefix("+++ ") || line.hasPrefix("diff ") || line.hasPrefix("index ") {
                tone = .header
            } else if line.hasPrefix("@@") {
                tone = .hunk
            } else if line.first == "+" {
                tone = .addition
            } else if line.first == "-" {
                tone = .deletion
            } else {
                tone = .context
            }
        }
    }

    public let language: String?
    public let copyText: String
    public let displayText: String
    public var isShortened: Bool { displayText.utf8.count < copyText.utf8.count }
    public let isClosed: Bool
    public let diffLines: [DiffLine]?

    init(_ text: String, language: String?, isClosed: Bool = true, shortened: Bool = false) {
        copyText = text
        displayText = shortened ? Self.excerpt(text) : text
        self.language = language
        self.isClosed = isClosed
        if ["diff", "patch"].contains(language?.lowercased() ?? ""), let lines = ChatMarkdown.lines(displayText) {
            diffLines = lines.map(DiffLine.init)
        } else {
            diffLines = nil
        }
    }

    static func excerpt(_ text: String) -> String {
        var bytes = 0, breaks = 0
        var end = text.startIndex
        while end < text.endIndex, breaks < 200 {
            let character = text[end]
            bytes += character.utf8.count
            guard bytes <= 16 * 1024 else { break }
            if character.isNewline { breaks += 1 }
            end = text.index(after: end)
        }
        return String(text[..<end])
    }
}
