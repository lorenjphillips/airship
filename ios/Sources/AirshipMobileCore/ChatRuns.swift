import Foundation

public struct ToolRun: Equatable, Identifiable, Sendable {
    private static let prefix = "tool-run:"
    public let id: String
    public let calls: [TranscriptEvent]

    init(_ calls: [TranscriptEvent]) {
        self.calls = calls
        id = Self.key(calls.first?.id ?? "")
    }

    static func key(_ event: String) -> String { prefix + event }
    static func event(_ id: String) -> String { names(id) ? String(id.dropFirst(prefix.count)) : id }
    static func names(_ id: String) -> Bool { id.hasPrefix(prefix) }

    public struct Summary: Equatable, Sendable {
        public let text: String
        public let failed: Int
        public let interrupted: Int
        public let running: String?

        public var outcomes: [String] {
            [failed > 0 ? "\(failed) failed" : nil, interrupted > 0 ? "\(interrupted) interrupted" : nil].compactMap { $0 }
        }
        public var label: String {
            ([text] + outcomes + [running.map { "Running " + $0 }].compactMap { $0 }).joined(separator: " · ")
        }
    }

    public var summary: Summary {
        var order: [String] = [], counts: [String: Int] = [:]
        var failed = 0, interrupted = 0, running: String?
        for call in calls {
            let category = Self.category(call.tool?.category)
            if counts[category] == nil { order.append(category) }
            counts[category, default: 0] += 1
            switch ChatTool.phase(call.tool) {
            case .request: running = ChatTool.title(call.tool)
            case .error: failed += 1
            case .interrupted: interrupted += 1
            case .result, .unknown: break
            }
        }
        let text = order.map { Self.phrase($0, counts[$0] ?? 0) }.joined(separator: ", ")
        return Summary(text: text.prefix(1).uppercased() + text.dropFirst(), failed: failed, interrupted: interrupted, running: running)
    }

    private static func category(_ value: String?) -> String {
        guard let value, ["shell", "read", "edit", "search", "web", "task", "plan"].contains(value) else { return "other" }
        return value
    }

    private static func phrase(_ category: String, _ count: Int) -> String {
        func counted(_ verb: String, _ noun: String) -> String { "\(verb) \(count) \(noun)\(count == 1 ? "" : "s")" }
        switch category {
        case "shell": return counted("ran", "shell command")
        case "read": return counted("read", "file")
        case "edit": return counted("edited", "file")
        case "search": return counted("searched", "time")
        case "web": return counted("fetched", "page")
        case "task": return counted("started", "agent")
        case "plan": return "updated the plan"
        default: return counted("used", "tool")
        }
    }
}

public enum ChatRow: Equatable, Identifiable, Sendable {
    case event(TranscriptEvent)
    case run(ToolRun, open: Bool)

    public var id: String {
        switch self {
        case .event(let event): event.id
        case .run(let run, _): run.id
        }
    }
}

public enum ProgressNote {
    static let limit = 600
    public static let previewLines = 4
    static func folds(_ text: String) -> Bool { text.count > limit }

    static func preview(_ blocks: [ChatBlock]) -> AttributedString {
        var preview = AttributedString(), length = 0
        for block in blocks where length <= limit {
            let line = block.content.inline
            if length > 0 { preview += AttributedString("\n") }
            preview += line
            length += line.characters.count + 1
        }
        return preview
    }
}

extension ChatBlock.Content {
    fileprivate var inline: AttributedString {
        switch self {
        case .literal(let text): AttributedString(text)
        case .paragraph(let text), .heading(_, let text), .quote(_, let text): text
        case .listItem(_, let marker, let text): AttributedString(marker + " ") + text
        case .code(let code): AttributedString(code.displayText.trimmingCharacters(in: .newlines))
        case .table(let header, _, let rows):
            ([header] + rows).map { cells in
                cells.dropFirst().reduce(cells.first ?? AttributedString()) { $0 + AttributedString(" · ") + $1 }
            }.reduce(AttributedString()) { $0.characters.isEmpty ? $1 : $0 + AttributedString("\n") + $1 }
        }
    }
}

extension TranscriptEvent {
    fileprivate var unfinished: Bool { [.error, .interrupted].contains(ChatTool.phase(tool)) }
}

extension ConversationTimeline {
    public func rows(revealing event: String? = nil) -> [ChatRow] {
        var rows: [ChatRow] = []
        var start = 0
        while start < events.count {
            let first = events[start]
            var end = start + 1
            while first.kind == "tool", end < events.count, events[end].kind == "tool" { end += 1 }
            let calls = Array(events[start..<end])
            start = end
            guard calls.count > 1 else { rows.append(.event(first)); continue }
            let run = ToolRun(calls), open = isOpen(run, revealing: event)
            rows.append(.run(run, open: open))
            rows += calls.filter { open || $0.unfinished }.map(ChatRow.event)
        }
        return rows
    }

    func rowID(_ id: String, revealing event: String? = nil) -> String {
        let member = ToolRun.event(id)
        guard let run = run(containing: member) else { return member }
        let open = isOpen(run, revealing: event)
        if ToolRun.names(id) { return open && id != run.id ? member : run.id }
        return open || run.calls.contains { $0.id == member && $0.unfinished } ? member : run.id
    }

    func folds(_ event: String) -> Bool {
        run(containing: event).map { !isOpen($0, revealing: nil) } ?? false
    }

    func disclosure(_ id: String, revealing revealed: String? = nil) -> (open: Bool, keys: Set<String>) {
        let event = ToolRun.event(id), run = run(containing: event)
        if ToolRun.names(id), let run { return (isOpen(run, revealing: revealed), Set(run.calls.map { ToolRun.key($0.id) })) }
        let single = run == nil && events.contains { $0.id == event && $0.kind == "tool" }
        return (event == revealed || expanded.contains(event), single ? [event, ToolRun.key(event)] : [event])
    }

    var turnToolCalls: Int {
        needsLatest || pendingCount > 0 ? 0 : events.reversed().prefix { $0.kind != "user" }.count { $0.kind == "tool" }
    }

    private func isOpen(_ run: ToolRun, revealing event: String?) -> Bool {
        run.calls.contains { $0.id == event || expanded.contains(ToolRun.key($0.id)) }
    }

    private func run(containing event: String) -> ToolRun? {
        guard let index = events.firstIndex(where: { $0.id == event }), events[index].kind == "tool" else { return nil }
        let start = events[..<index].lastIndex { $0.kind != "tool" }.map { $0 + 1 } ?? 0
        let end = events[index...].firstIndex { $0.kind != "tool" } ?? events.count
        return end - start > 1 ? ToolRun(Array(events[start..<end])) : nil
    }
}
