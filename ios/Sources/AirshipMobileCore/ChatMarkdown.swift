import Foundation

struct ChatMarkdown {
    private let source: String
    private let lines: [Substring]
    private var index = 0
    private var listColumns: [Int] = []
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
        var breaks = text.lazy.filter(\.isNewline).makeIterator()
        for run in parsed.runs {
            var attributes = AttributeContainer()
            attributes.inlinePresentationIntent = run.inlinePresentationIntent
            if let link = run.link, link.scheme?.lowercased() == "https", link.host?.isEmpty == false,
               link.user == nil, link.password == nil {
                attributes.link = link
            }
            let characters = parsed[run.range].characters.map { character in
                character.isNewline ? (breaks.next() ?? character) : character
            }
            result.append(AttributedString(String(characters), attributes: attributes))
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
        let indent = Self.indent(line)
        while let last = listColumns.last, last > indent { listColumns.removeLast() }
        let base = listColumns.last ?? 0
        if indent >= base + 4 { return indentedCode(minimum: base + 4) }
        if let marker = Self.listMarker(content) {
            let remainder = content[marker.endIndex...]
            let column = indent + marker.count
            let padding = Self.indent(remainder, from: column) - column
            listColumns.append(column + (padding <= 4 ? padding : 1))
            index += 1
            return .listItem(depth: listColumns.count - 1, marker: String(marker), text: inline(remainder.dropFirst()))
        }
        if let fence = Fence(content) { return code(fence, base: base) }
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
        repeat {
            index += 1
            guard index < lines.count else { break }
            let next = lines[index].drop(while: \.isHorizontalSpace)
            if next.isEmpty { break }
            let column = Self.indent(lines[index])
            let parent = listColumns.last(where: { $0 <= column }) ?? 0
            if column >= parent + 4 { continue }
            if next.first == ">" || Self.heading(next) != nil || Self.listMarker(next) != nil
                || Fence(next) != nil || tableHeader() != nil || startsDiff { break }
        } while true
        return .paragraph(inline(source[line.startIndex..<lines[index - 1].endIndex]))
    }

    private static func indent(_ line: Substring, from column: Int = 0) -> Int {
        line.prefix(while: \.isHorizontalSpace).reduce(column) { $0 + ($1 == "\t" ? 4 - $0 % 4 : 1) }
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

        init?(_ trimmed: Substring) {
            guard let first = trimmed.first, first == "`" || first == "~" else { return nil }
            marker = first
            let opening = trimmed.prefix(while: { $0 == first })
            width = opening.count
            let info = trimmed[opening.endIndex...]
            guard width >= 3, first != "`" || !info.contains("`") else { return nil }
            language = info.split(maxSplits: 1, whereSeparator: \.isWhitespace).first.map(String.init)
        }

        func closes(_ trimmed: Substring) -> Bool {
            let end = trimmed.prefix(while: { $0 == marker })
            return end.count >= width && trimmed[end.endIndex...].allSatisfy(\.isHorizontalSpace)
        }
    }

    private mutating func code(_ fence: Fence, base: Int) -> ChatBlock.Content {
        index += 1
        let start = nextLineStart
        var closed = false
        while index < lines.count {
            let indent = Self.indent(lines[index])
            let content = lines[index].drop(while: \.isHorizontalSpace)
            if indent < base && !content.isEmpty { break }
            if indent < base + 4 && fence.closes(content) {
                closed = true
                break
            }
            index += 1
        }
        let text = String(source[start..<nextLineStart])
        if closed { index += 1 }
        return .code(ChatCode(text, language: fence.language, isClosed: closed))
    }

    private mutating func indentedCode(minimum: Int) -> ChatBlock.Content {
        let start = nextLineStart
        var end = start
        while index < lines.count {
            let line = lines[index]
            let blank = line.allSatisfy(\.isHorizontalSpace)
            guard blank || Self.indent(line) >= minimum else { break }
            index += 1
            if !blank { end = nextLineStart }
        }
        return .code(ChatCode(String(source[start..<end]), language: nil))
    }

    private var startsDiff: Bool {
        lines[index].hasPrefix("diff --git ") || (lines[index].hasPrefix("--- ") &&
            index + 1 < lines.count && lines[index + 1].hasPrefix("+++ "))
    }

    private struct Hunk {
        var old: Int
        var new: Int

        init?(_ line: Substring) {
            func count(_ range: Substring, sign: Character) -> Int? {
                guard range.first == sign else { return nil }
                let parts = range.dropFirst().split(separator: ",", maxSplits: 1, omittingEmptySubsequences: false)
                guard let start = Int(parts[0]), start >= 0 else { return nil }
                return parts.count == 1 ? 1 : Int(parts[1])
            }
            let fields = line.split(separator: " ", maxSplits: 4)
            guard fields.count >= 4, fields[0] == "@@", fields[3] == "@@",
                  let old = count(fields[1], sign: "-"), old >= 0,
                  let new = count(fields[2], sign: "+"), new >= 0 else { return nil }
            self.old = old
            self.new = new
        }

        mutating func consume(_ line: Substring) -> Bool {
            switch line.first {
            case "-" where old > 0: old -= 1
            case "+" where new > 0: new -= 1
            case " ", nil:
                guard old > 0, new > 0 else { return false }
                old -= 1
                new -= 1
            default: return false
            }
            return true
        }
    }

    private mutating func diff() -> ChatBlock.Content {
        let start = nextLineStart
        var hunk: Hunk?
        while index < lines.count {
            let line = lines[index]
            if hunk?.consume(line) == true || line.hasPrefix("\\ ") {
                index += 1
                continue
            }
            if startsDiff {
                hunk = nil
            } else if line.hasPrefix("@@") {
                hunk = Hunk(line)
            } else {
                let body = hunk == nil && line.first.map { "+- ".contains($0) } == true
                guard body || line.hasPrefix("index ") else { break }
            }
            index += 1
        }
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
