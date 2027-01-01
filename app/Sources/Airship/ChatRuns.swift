import Foundation

struct ToolRun: Identifiable {
    private static let prefix = "tool-run:"
    let id: String
    let calls: [ChatItem]

    init(_ calls: [ChatItem]) {
        self.calls = calls
        id = Self.key(calls.first?.id ?? "")
    }

    static func key(_ event: String) -> String { prefix + event }
    static func event(_ id: String) -> String { id.hasPrefix(prefix) ? String(id.dropFirst(prefix.count)) : id }
    static func names(_ id: String) -> Bool { id.hasPrefix(prefix) }

    struct Summary: Equatable {
        let text: String
        let failed: Int
        let interrupted: Int
        let unconfirmed: Int
        let active: Bool
        let running: String?
    }

    func summary(live: Bool = true) -> Summary {
        var order: [String] = [], counts: [String: Int] = [:]
        var failed = 0, interrupted = 0, unconfirmed = 0, running: TranscriptEvent?
        for call in calls {
            let event = call.event
            let category = Self.category(event.tool?.category)
            if counts[category] == nil { order.append(category) }
            counts[category, default: 0] += 1
            switch event.tool?.state(live: live) {
            case "running": running = event
            case "error": failed += 1
            case "interrupted": interrupted += 1
            case "unconfirmed": unconfirmed += 1
            default: break
            }
        }
        let text = order.map { Self.phrase($0, counts[$0] ?? 0) }.joined(separator: ", ")
        return Summary(text: text.prefix(1).uppercased() + text.dropFirst(), failed: failed, interrupted: interrupted, unconfirmed: unconfirmed,
                       active: running != nil, running: running.map { [$0.toolTitle, $0.tool?.progressLine].compactMap { $0 }.joined(separator: " · ") })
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

struct ChatRow: Identifiable {
    enum Content {
        case event(ChatItem)
        case run(ToolRun, open: Bool)
    }
    let id: String
    let content: Content
    let gap: Double
}

enum ProgressNote {
    static let limit = 600
    static let previewLines = 4
    static func folds(_ text: String) -> Bool { text.count > limit }
}

extension ChatHistory {
    func rows(revealing event: String? = nil, openAll: Bool = false) -> [ChatRow] {
        var rows: [ChatRow] = []
        rows.reserveCapacity(items.count)
        var start = 0
        func append(_ item: ChatItem, gap id: String) {
            rows.append(ChatRow(id: item.id, content: .event(item), gap: gaps[id] ?? 18))
        }
        while start < items.count {
            let first = items[start]
            var end = start + 1
            while first.kind == "tool", end < items.count, items[end].kind == "tool" { end += 1 }
            let calls = Array(items[start..<end])
            start = end
            guard calls.count > 1, let last = calls.last else { append(first, gap: first.id); continue }
            let run = ToolRun(calls)
            let open = openAll || isOpen(run, revealing: event)
            let shown = open ? calls : calls.filter(\.failed)
            rows.append(ChatRow(id: run.id, content: .run(run, open: open),
                                gap: shown.isEmpty ? gaps[last.id] ?? 18 : Self.gap(after: "tool", before: "tool")))
            for call in shown { append(call, gap: call.id == shown.last?.id ? last.id : call.id) }
        }
        return rows
    }

    func rowID(_ id: String, revealing event: String? = nil) -> String {
        let member = ToolRun.event(id)
        guard let run = run(containing: member) else { return member }
        let open = isOpen(run, revealing: event)
        if ToolRun.names(id) { return open ? (id == run.id ? id : member) : run.id }
        return open || run.calls.contains { $0.id == member && $0.failed } ? member : run.id
    }

    func summaryID(_ id: String) -> String? {
        ToolRun.names(id) ? run(containing: ToolRun.event(id))?.id : nil
    }

    func folds(_ event: String) -> Bool {
        run(containing: event).map { !isOpen($0, revealing: nil) } ?? false
    }

    func disclosure(_ id: String, revealing revealed: String? = nil) -> (open: Bool, keys: Set<String>) {
        let event = ToolRun.event(id), run = run(containing: event)
        if ToolRun.names(id), let run { return (isOpen(run, revealing: revealed), Set(run.calls.map { ToolRun.key($0.id) })) }
        let single = run == nil && items.contains { $0.id == event && $0.kind == "tool" }
        return (event == revealed || expanded.contains(event), single ? [event, ToolRun.key(event)] : [event])
    }

    var turnToolCalls: Int {
        needsLatest ? 0 : items.reversed().prefix { $0.kind != "user" }.count { $0.kind == "tool" }
    }

    func openRunKey(at index: Int) -> String? {
        guard items.indices.contains(index), let run = run(containing: items[index].id), isOpen(run, revealing: nil) else { return nil }
        return ToolRun.key(items[index].id)
    }

    private func isOpen(_ run: ToolRun, revealing event: String?) -> Bool {
        run.calls.contains { $0.id == event || expanded.contains(ToolRun.key($0.id)) }
    }

    private func run(containing event: String) -> ToolRun? {
        guard let index = items.firstIndex(where: { $0.id == event }), items[index].kind == "tool" else { return nil }
        let start = items[..<index].lastIndex { $0.kind != "tool" }.map { $0 + 1 } ?? 0
        let end = items[index...].firstIndex { $0.kind != "tool" } ?? items.count
        return end - start > 1 ? ToolRun(Array(items[start..<end])) : nil
    }
}

@MainActor extension ChatSession {
    var revealed: String? { find.open ? find.current?.event : nil }
    var rows: [ChatRow] { history.rows(revealing: revealed) }
    func rowID(_ id: String) -> String { history.rowID(id, revealing: revealed) }
    func selectToolRow() -> String? {
        guard let selected = selectedToolID else { return nil }
        let row = history.summaryID(selected) ?? rowID(selected)
        if ToolRun.names(row) { selectedToolID = row }
        return row
    }
}
