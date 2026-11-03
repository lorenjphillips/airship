import Foundation
import SwiftUI
import Observation

/// Prepared once on insertion/replacement, never from a row's body.
struct ChatBlock: Equatable, Identifiable {
    var id: Int
    var kind: String
    var text: String
    var rich: AttributedString
    static func parse(_ text: String) -> [ChatBlock] {
        var blocks: [ChatBlock] = [], code: [String]? = nil, language = ""
        func append(_ kind: String, _ value: String) {
            var rich = (try? AttributedString(markdown: value, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace))) ?? AttributedString(value)
            for run in rich.runs where run.inlinePresentationIntent?.contains(.code) == true {
                rich[run.range].font = .system(size: 12, design: .monospaced)
            }
            blocks.append(ChatBlock(id: blocks.count, kind: kind, text: value, rich: rich))
        }
        var paragraph: [String] = []
        func flush() { if !paragraph.isEmpty { append("text", paragraph.joined(separator: "\n")); paragraph = [] } }
        for raw in text.components(separatedBy: "\n") {
            if raw.hasPrefix("```") {
                flush()
                if let lines = code { append("code:" + language, lines.joined(separator: "\n")); code = nil }
                else { code = []; language = String(raw.dropFirst(3)) }
            } else if code != nil { code?.append(raw) }
            else if raw.isEmpty { flush() }
            else if raw.hasPrefix("#") {
                flush(); let prefix = raw.prefix(while: { $0 == "#" }); append("h\(min(prefix.count, 3))", raw.dropFirst(prefix.count).trimmingCharacters(in: .whitespaces))
            } else if raw.hasPrefix("- ") || raw.hasPrefix("* ") {
                flush(); append("list", "• " + raw.dropFirst(2))
            } else { paragraph.append(raw) }
        }
        flush(); if let code { append("code:" + language, code.joined(separator: "\n")) }
        return blocks
    }
}
struct ChatItem: Equatable, Identifiable {
    var event: TranscriptEvent
    var blocks: [ChatBlock]
    var diff: [String]
    var id: String { event.id }
    init(_ event: TranscriptEvent, reusing prior: ChatItem? = nil) {
        self.event = event
        if let prior, prior.event.text == event.text { blocks = prior.blocks }
        else { blocks = ChatPreparation.shared.take(event.text ?? "") ?? ChatBlock.parse(event.text ?? "") }
        if let prior, prior.event.tool?.result?.diff == event.tool?.result?.diff { diff = prior.diff }
        else { diff = event.tool?.result?.diff?.components(separatedBy: "\n") ?? [] }
    }
}

final class ChatPreparation: @unchecked Sendable {
    static let shared = ChatPreparation()
    private let lock = NSLock()
    private var blocks: [String: [ChatBlock]] = [:]
    private var order: [String] = []
    func prepare(_ events: [TranscriptEvent]) {
        for event in events.suffix(ChatHistory.limit) {
            guard let text = event.text, !text.isEmpty, lock.withLock({ blocks[text] == nil }) else { continue }
            let parsed = ChatBlock.parse(text)
            lock.withLock {
                guard blocks[text] == nil else { return }
                blocks[text] = parsed; order.append(text)
                if order.count > ChatHistory.limit { blocks.removeValue(forKey: order.removeFirst()) }
            }
        }
    }
    func take(_ text: String) -> [ChatBlock]? {
        lock.withLock {
            guard let parsed = blocks.removeValue(forKey: text) else { return nil }
            order.removeAll { $0 == text }
            return parsed
        }
    }
}

/// Only the current window is retained, including its prepared markdown. Paging replaces the
/// far edge; live arrival while browsing earlier history waits behind Jump to latest.
@Observable final class ChatHistory {
    static let limit = 400
    private(set) var items: [ChatItem] = []
    private var indices: [String: Int] = [:]
    private(set) var preparations = 0
    var before: String?
    var browsing = false
    var pending = 0
    var revision = 0
    func reset() { items = []; indices = [:]; before = nil; browsing = false; pending = 0; revision += 1 }
    func apply(_ events: [TranscriptEvent], earlier: Bool = false) {
        var additions: [ChatItem] = []
        var changed = false
        let window = earlier ? Array(events.prefix(Self.limit)) : Array(events.suffix(Self.limit))
        let latest = Dictionary(window.map { ($0.id, $0) }, uniquingKeysWith: { _, last in last })
        var processed = Set<String>()
        for raw in window {
            guard processed.insert(raw.id).inserted, let event = latest[raw.id] else { continue }
            if let index = indices[event.id] {
                if items[index].event != event { items[index] = ChatItem(event, reusing: items[index]); preparations += 1; changed = true }
            } else {
                if browsing && !earlier { pending += 1; continue }
                additions.append(ChatItem(event)); preparations += 1; changed = true
            }
        }
        guard changed else { return }
        if earlier { items = Array((additions + items).prefix(Self.limit)) }
        else { items.append(contentsOf: additions); if items.count > Self.limit { items = Array(items.suffix(Self.limit)) } }
        indices = Dictionary(uniqueKeysWithValues: items.enumerated().map { ($0.element.id, $0.offset) })
        revision += 1
    }
    func replace(_ page: TranscriptPage) {
        let cached = Dictionary(uniqueKeysWithValues: items.map { ($0.id, $0) })
        var seen = Set<String>()
        items = (page.events ?? []).suffix(Self.limit).filter { seen.insert($0.id).inserted }.map { event in
            if let item = cached[event.id], item.event == event { return item }
            preparations += 1; return ChatItem(event, reusing: cached[event.id])
        }
        indices = Dictionary(uniqueKeysWithValues: items.enumerated().map { ($0.element.id, $0.offset) })
        before = page.before; browsing = false; pending = 0; revision += 1
    }
}
