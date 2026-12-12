import Foundation

struct ChatMarkdown {
    private let source: String
    private let lines: [Substring]
    private var index = 0
    private var indents: [Int] = []
    private var inlineBudget = 1024
    private var cellBudget = 1024

    static func lines(_ text: String) -> [Substring]? {
        guard text.utf8.count <= 128 * 1024 else { return nil }
        var lines = text.split(maxSplits: 4096, omittingEmptySubsequences: false, whereSeparator: \.isNewline)
        if lines.last?.isEmpty == true { lines.removeLast() }
        return lines.count <= 4096 ? lines : nil
    }

    static func prepare(_ text: String, event: String) -> [ChatBlock] {
        guard let lines = lines(text) else { return [ChatBlock(event: event, line: 0, content: .literal(text))] }
        var parser = ChatMarkdown(source: text, lines: lines)
        var blocks: [ChatBlock] = []
        while parser.index < lines.count {
            let start = parser.index
            if blocks.count == 256 {
                let tail = String(text[lines[start].startIndex...])
                blocks.append(ChatBlock(event: event, line: start, content: .literal(tail)))
                break
            }
            if let block = parser.next() {
                blocks.append(ChatBlock(event: event, line: start, content: block))
            }
        }
        return blocks
    }

    private mutating func inline(_ text: Substring) -> AttributedString {
        let plain = String(text)
        guard inlineBudget > 0, plain.utf8.count <= 8192,
              plain.contains(where: { "*_`[<~\\&".contains($0) }) else { return AttributedString(plain) }
        let options = AttributedString.MarkdownParsingOptions(interpretedSyntax: .inlineOnlyPreservingWhitespace)
        inlineBudget -= 1
        guard let parsed = try? AttributedString(markdown: plain, options: options) else { return AttributedString(plain) }
        guard parsed.runs.count <= inlineBudget else { return AttributedString(plain) }
        inlineBudget -= parsed.runs.count
        var result = AttributedString()
        for run in parsed.runs {
            var attributes = AttributeContainer()
            attributes.inlinePresentationIntent = run.inlinePresentationIntent
            if let link = run.link, link.scheme?.lowercased() == "https", link.host?.isEmpty == false,
               link.user == nil, link.password == nil {
                attributes.link = link
            }
            var span = AttributedString(parsed[run.range])
            span.setAttributes(attributes)
            result.append(span)
        }
        return result
    }

    private mutating func next() -> ChatBlock.Content? {
        let line = lines[index]
        let content = line.drop(while: \.isHorizontalSpace)
        if content.isEmpty {
            index += 1
            return nil
        }
        if let marker = Self.listMarker(content) {
            let indent = line.prefix(while: \.isHorizontalSpace).reduce(0) { $0 + ($1 == "\t" ? 4 : 1) }
            while let last = indents.last, last > indent { indents.removeLast() }
            if indents.last != indent { indents.append(indent) }
            index += 1
            return .listItem(depth: indents.count - 1, marker: String(marker), text: inline(content[marker.endIndex...].dropFirst()))
        }
        indents.removeAll(keepingCapacity: true)
        if let fence = Fence(line) { return code(fence) }
        if let level = Self.heading(content) {
            index += 1
            return .heading(level: level, text: inline(content.dropFirst(level + 1)))
        }
        if content.first == ">" {
            var body = content
            var depth = 0
            while depth < 16, body.first == ">" {
                body.removeFirst()
                if body.first == " " { body.removeFirst() }
                depth += 1
            }
            index += 1
            return .quote(depth: depth, text: inline(body))
        }
        if let table = tableHeader() { return tableBlock(table) }
        if startsDiff { return diff() }
        var paragraph = AttributedString()
        repeat {
            let current = lines[index]
            paragraph.append(inline(current))
            index += 1
            guard index < lines.count else { break }
            let next = lines[index].drop(while: \.isHorizontalSpace)
            if next.isEmpty || next.first == ">" || Self.heading(next) != nil || Self.listMarker(next) != nil
                || Fence(lines[index]) != nil || tableHeader() != nil || startsDiff { break }
            paragraph.append(AttributedString(String(source[current.endIndex..<nextLineStart])))
        } while true
        return .paragraph(paragraph)
    }

    private var nextLineStart: String.Index {
        index < lines.count ? lines[index].startIndex : source.endIndex
    }

    private static func heading(_ text: Substring) -> Int? {
        let hashes = text.prefix(while: { $0 == "#" })
        guard (1...6).contains(hashes.count), text[hashes.endIndex...].first?.isHorizontalSpace == true else { return nil }
        return hashes.count
    }

    private static func listMarker(_ text: Substring) -> Substring? {
        guard let first = text.first else { return nil }
        let digits = text.prefix(while: { $0.isASCII && $0.isNumber })
        guard "-*+".contains(first) || ((1...9).contains(digits.count) &&
            text[digits.endIndex...].first.map { ".)".contains($0) } == true) else { return nil }
        let marker = text.prefix(digits.count + 1)
        return text[marker.endIndex...].first?.isHorizontalSpace == true ? marker : nil
    }

    private struct Fence {
        let marker: Character
        let width: Int
        let language: String?

        init?(_ line: Substring) {
            guard !line.hasPrefix("    ") else { return nil }
            let trimmed = line.drop(while: { $0 == " " })
            guard let first = trimmed.first, first == "`" || first == "~" else { return nil }
            marker = first
            let opening = trimmed.prefix(while: { $0 == first })
            width = opening.count
            let info = line[opening.endIndex...]
            guard width >= 3, first != "`" || !info.contains("`") else { return nil }
            language = info.split(maxSplits: 1, whereSeparator: \.isWhitespace).first.map(String.init)
        }

        func closes(_ line: Substring) -> Bool {
            guard !line.hasPrefix("    ") else { return false }
            let trimmed = line.drop(while: { $0 == " " })
            let end = trimmed.prefix(while: { $0 == marker })
            return end.count >= width && trimmed[end.endIndex...].allSatisfy(\.isHorizontalSpace)
        }
    }

    private mutating func code(_ fence: Fence) -> ChatBlock.Content {
        index += 1
        let start = nextLineStart
        while index < lines.count && !fence.closes(lines[index]) { index += 1 }
        let text = String(source[start..<nextLineStart])
        let closed = index < lines.count
        if closed { index += 1 }
        return .code(ChatCode(text, language: fence.language, isClosed: closed))
    }

    private var startsDiff: Bool {
        lines[index].hasPrefix("diff --git ") || (lines[index].hasPrefix("--- ") &&
            index + 1 < lines.count && lines[index + 1].hasPrefix("+++ "))
    }

    private mutating func diff() -> ChatBlock.Content {
        let start = nextLineStart
        repeat {
            index += 1
        } while index < lines.count && (lines[index].hasPrefix("index ") || startsDiff ||
            lines[index].first.map { "+- @\\".contains($0) } == true)
        return .code(ChatCode(String(source[start..<nextLineStart]), language: "diff"))
    }

    private struct TableHeader {
        let cells: [Substring]
        let alignment: [ChatBlock.Alignment]
    }

    private func tableHeader() -> TableHeader? {
        guard index + 1 < lines.count, lines[index + 1].contains("-"),
              let cells = Self.cells(lines[index]), let dividers = Self.cells(lines[index + 1]),
              cells.count == dividers.count, cells.count <= cellBudget else { return nil }
        var alignment: [ChatBlock.Alignment] = []
        for divider in dividers {
            var rule = divider
            let left = rule.first == ":"
            if left { rule.removeFirst() }
            let right = rule.last == ":"
            if right { rule.removeLast() }
            guard !rule.isEmpty, rule.allSatisfy({ $0 == "-" }) else { return nil }
            alignment.append(right ? (left ? .center : .trailing) : .leading)
        }
        return TableHeader(cells: cells, alignment: alignment)
    }

    private static func cells(_ line: Substring) -> [Substring]? {
        guard line.contains("|") else { return nil }
        var escaped = false
        var parts = line.split(maxSplits: 34, omittingEmptySubsequences: false) { character in
            defer { escaped = !escaped && character == "\\" }
            return character == "|" && !escaped
        }
        guard parts.count > 1 else { return nil }
        if parts.first?.allSatisfy(\.isHorizontalSpace) == true { parts.removeFirst() }
        if parts.last?.allSatisfy(\.isHorizontalSpace) == true { parts.removeLast() }
        guard (1...32).contains(parts.count) else { return nil }
        return parts.map { part in
            var cell = part.drop(while: \.isHorizontalSpace)
            while cell.last?.isHorizontalSpace == true { cell.removeLast() }
            return cell
        }
    }

    private mutating func tableBlock(_ table: TableHeader) -> ChatBlock.Content {
        let header = table.cells.map { inline($0) }
        cellBudget -= header.count
        index += 2
        var rows: [[AttributedString]] = []
        while index < lines.count, rows.count < 128, cellBudget >= header.count,
              let cells = Self.cells(lines[index]), cells.count == header.count {
            rows.append(cells.map { inline($0) })
            cellBudget -= cells.count
            index += 1
        }
        return .table(header: header, alignment: table.alignment, rows: rows)
    }
}

private extension Character {
    var isHorizontalSpace: Bool { self == " " || self == "\t" }
}
