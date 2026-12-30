import Foundation

enum MarkdownAlignment: Hashable, Sendable {
    case leading, center, trailing
}

indirect enum MarkdownBlock: Hashable, Sendable {
    case paragraph(String)
    case source(String)
    case heading(level: Int, text: String)
    case code(language: String, text: String)
    case list(ordered: Bool, start: Int, items: [[MarkdownBlock]])
    case quote([MarkdownBlock])
    case table(header: [String], alignments: [MarkdownAlignment], rows: [[String]])
    case rule
}

struct MarkdownDocument: Equatable, Sendable {
    var blocks: [MarkdownBlock]
    var stableUTF8 = 0
    var stableBlocks = 0

    func updating(from previous: String, to text: String) -> MarkdownDocument {
        let normalized = text.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
        let old = previous.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
        guard stableUTF8 > 0, normalized.utf8.starts(with: old.utf8) else { return Self.parse(text) }
        let tail = Self.parse(String(decoding: normalized.utf8.dropFirst(stableUTF8), as: UTF8.self))
        return MarkdownDocument(blocks: blocks.prefix(stableBlocks) + tail.blocks,
                                stableUTF8: stableUTF8 + tail.stableUTF8, stableBlocks: stableBlocks + tail.stableBlocks)
    }

    static func == (lhs: Self, rhs: Self) -> Bool { lhs.blocks == rhs.blocks }

    static func parse(_ text: String) -> MarkdownDocument {
        let normalized = text.replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
        var parser = MarkdownParser(lines: normalized.split(separator: "\n", omittingEmptySubsequences: false)
            .map { MarkdownLine(Array($0.utf8)) })
        let blocks = parser.parseBlocks(prefixes: [], depth: 0)
        let stable = parser.lines.prefix(parser.restartLine).reduce(0) { $0 + $1.bytes.count + 1 }
        return MarkdownDocument(blocks: blocks, stableUTF8: stable, stableBlocks: parser.stableBlocks)
    }
}

private struct MarkdownLine {
    let bytes: [UInt8]
    let indentation: Int
    let contentOffset: Int
    let isBlank: Bool

    init(_ bytes: [UInt8]) {
        self.bytes = bytes
        var offset = 0
        var columns = 0
        while offset < bytes.count {
            if bytes[offset] == 32 {
                columns += 1
            } else if bytes[offset] == 9 {
                columns += 4
            } else {
                break
            }
            offset += 1
        }
        indentation = columns
        contentOffset = offset
        isBlank = offset == bytes.count || String(decoding: bytes[offset...], as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    func removingIndent(_ columns: Int) -> MarkdownLine {
        var offset = 0
        var removed = 0
        while offset < contentOffset && removed < columns {
            removed += bytes[offset] == 9 ? 4 : 1
            offset += 1
        }
        let remainder = Array(bytes[offset...])
        return MarkdownLine(Array(repeating: 32, count: max(0, removed - columns)) + remainder)
    }

    var paragraphText: String {
        let value = String(decoding: removingIndent(3).bytes, as: UTF8.self)
        var end = value.endIndex
        while end > value.startIndex {
            let previous = value.index(before: end)
            guard value[previous].unicodeScalars.allSatisfy({ CharacterSet.whitespaces.contains($0) }) else {
                break
            }
            end = previous
        }
        return String(value[..<end])
    }
}

private struct MarkdownFence {
    let character: UInt8
    let length: Int
    let indentation: Int
    let language: String

    func closes(_ line: MarkdownLine) -> Bool {
        guard line.indentation <= 3 else { return false }
        var end = line.contentOffset
        while end < line.bytes.count && line.bytes[end] == character {
            end += 1
        }
        return end - line.contentOffset >= length && String(decoding: line.bytes[end...], as: UTF8.self)
            .trimmingCharacters(in: .whitespaces).isEmpty
    }
}

private struct MarkdownListMarker {
    let ordered: Bool
    let start: Int
    let character: UInt8
    let indentation: Int
    let contentColumn: Int
}

private enum MarkdownPrefix {
    case quote
    case item(firstLine: Int, contentColumn: Int)
}

private struct MarkdownResolvedLine {
    let line: MarkdownLine
    let matchedPrefixes: Int
    let missingItem: Bool
}

private enum MarkdownStart {
    case heading(level: Int, text: String)
    case fence(MarkdownFence)
    case list(MarkdownListMarker)
    case quote
    case table(columns: Int, header: [String], alignments: [MarkdownAlignment])
    case rule

    var interruptsParagraph: Bool {
        if case .list(let marker) = self {
            return !marker.ordered || marker.start == 1
        }
        return true
    }
}

private struct MarkdownParser {
    let lines: [MarkdownLine]
    var index = 0
    var restartLine = 0
    var stableBlocks = 0
    static let tableCellLimit = 512

    func resolve(_ position: Int, prefixes: [MarkdownPrefix]) -> MarkdownResolvedLine? {
        guard position < lines.count else { return nil }
        var line = lines[position]
        for (matched, prefix) in prefixes.enumerated() {
            switch prefix {
            case .quote:
                guard let offset = quoteOffset(line) else {
                    return MarkdownResolvedLine(line: line, matchedPrefixes: matched, missingItem: false)
                }
                line = MarkdownLine(Array(line.bytes[offset...]))
            case .item(let firstLine, let contentColumn):
                guard position == firstLine || line.isBlank || line.indentation >= contentColumn else {
                    return MarkdownResolvedLine(line: line, matchedPrefixes: matched, missingItem: true)
                }
                if position == firstLine {
                    line = MarkdownLine(Array(line.bytes.dropFirst(line.contentOffset + contentColumn - line.indentation)))
                } else {
                    line = line.removingIndent(contentColumn)
                }
            }
        }
        return MarkdownResolvedLine(line: line, matchedPrefixes: prefixes.count, missingItem: false)
    }

    func fullLine(_ position: Int, prefixes: [MarkdownPrefix]) -> MarkdownLine? {
        guard let resolved = resolve(position, prefixes: prefixes), resolved.matchedPrefixes == prefixes.count else {
            return nil
        }
        return resolved.line
    }

    mutating func parseBlocks(prefixes: [MarkdownPrefix], depth: Int) -> [MarkdownBlock] {
        var blocks: [MarkdownBlock] = []
        while let line = fullLine(index, prefixes: prefixes) {
            if line.isBlank {
                index += 1
                continue
            }
            if prefixes.isEmpty && index < lines.count - 2 {
                restartLine = index
                stableBlocks = blocks.count
            }
            guard depth < 16, let start = blockStart(line, position: index, prefixes: prefixes) else {
                blocks.append(parseParagraph(prefixes: prefixes, depth: depth))
                continue
            }
            switch start {
            case .heading(let level, let text):
                blocks.append(.heading(level: level, text: text))
                index += 1
            case .fence(let fence):
                blocks.append(parseCode(fence, prefixes: prefixes))
            case .list(let marker):
                blocks.append(parseList(marker, prefixes: prefixes, depth: depth))
            case .quote:
                blocks.append(.quote(parseBlocks(prefixes: prefixes + [.quote], depth: depth + 1)))
            case .table(let columns, let header, let alignments):
                blocks.append(parseTable(columns: columns, header: header, alignments: alignments, prefixes: prefixes))
            case .rule:
                blocks.append(.rule)
                index += 1
            }
        }
        return blocks
    }

    mutating func parseTable(columns: Int, header: [String], alignments: [MarkdownAlignment],
                             prefixes: [MarkdownPrefix]) -> MarkdownBlock {
        let start = index
        index += 2
        while let row = fullLine(index, prefixes: prefixes), !row.isBlank, row.bytes.contains(124) {
            index += 1
        }
        let rowCount = index - start - 1
        guard rowCount <= Self.tableCellLimit / columns else {
            let source = (start..<index).compactMap { position in
                fullLine(position, prefixes: prefixes).map { String(decoding: $0.bytes, as: UTF8.self) }
            }.joined(separator: "\n")
            return .source(source)
        }
        var rows: [[String]] = []
        for position in (start + 2)..<index {
            guard let row = fullLine(position, prefixes: prefixes) else { continue }
            var cells: [String] = []
            tableCells(row) { if cells.count < columns { cells.append($0) } }
            cells.append(contentsOf: repeatElement("", count: columns - cells.count))
            rows.append(cells)
        }
        return .table(header: header, alignments: alignments, rows: rows)
    }

    mutating func parseParagraph(prefixes: [MarkdownPrefix], depth: Int) -> MarkdownBlock {
        var content: [String] = []
        while let resolved = resolve(index, prefixes: prefixes), !resolved.line.isBlank {
            let complete = resolved.matchedPrefixes == prefixes.count
            if !content.isEmpty {
                if !complete && resolved.missingItem && listMarker(resolved.line) != nil {
                    break
                }
                if depth < 16 || !complete {
                    let matched = Array(prefixes.prefix(resolved.matchedPrefixes))
                    if let start = blockStart(resolved.line, position: index, prefixes: matched), start.interruptsParagraph {
                        break
                    }
                }
            } else if !complete {
                break
            }
            content.append(resolved.line.paragraphText)
            index += 1
        }
        return .paragraph(content.joined(separator: "\n"))
    }

    mutating func parseCode(_ fence: MarkdownFence, prefixes: [MarkdownPrefix]) -> MarkdownBlock {
        index += 1
        var content: [String] = []
        while let line = fullLine(index, prefixes: prefixes) {
            index += 1
            if fence.closes(line) {
                break
            }
            content.append(String(decoding: line.removingIndent(fence.indentation).bytes, as: UTF8.self))
        }
        return .code(language: fence.language, text: content.joined(separator: "\n"))
    }

    mutating func parseList(_ first: MarkdownListMarker, prefixes: [MarkdownPrefix], depth: Int) -> MarkdownBlock {
        var items: [[MarkdownBlock]] = []
        while let line = fullLine(index, prefixes: prefixes), !isRule(line), let marker = listMarker(line),
              marker.ordered == first.ordered, marker.character == first.character, marker.indentation == first.indentation {
            let item = MarkdownPrefix.item(firstLine: index, contentColumn: marker.contentColumn)
            items.append(parseBlocks(prefixes: prefixes + [item], depth: depth + 1))
        }
        return .list(ordered: first.ordered, start: first.start, items: items)
    }

    func blockStart(_ line: MarkdownLine, position: Int, prefixes: [MarkdownPrefix]) -> MarkdownStart? {
        if let heading = heading(line) { return heading }
        if let fence = fence(line) { return .fence(fence) }
        if isRule(line) { return .rule }
        if let marker = listMarker(line) { return .list(marker) }
        if quoteOffset(line) != nil { return .quote }
        if line.bytes.contains(124), let delimiter = fullLine(position + 1, prefixes: prefixes) {
            var alignments: [MarkdownAlignment] = []
            var columns = 0
            var valid = true
            tableCells(delimiter) { cell in
                guard let value = alignment(cell) else { valid = false; return }
                columns += 1
                if columns <= Self.tableCellLimit { alignments.append(value) }
            }
            guard valid, columns > 0 else { return nil }
            var header: [String] = []
            var width = 0
            tableCells(line) { cell in
                width += 1
                if width <= Self.tableCellLimit { header.append(cell) }
            }
            if width == columns {
                return .table(columns: columns, header: header, alignments: alignments)
            }
        }
        return nil
    }

    func heading(_ line: MarkdownLine) -> MarkdownStart? {
        guard line.indentation <= 3 else { return nil }
        let bytes = line.bytes
        var offset = line.contentOffset
        while offset < bytes.count && bytes[offset] == 35 {
            offset += 1
        }
        let level = offset - line.contentOffset
        guard (1...6).contains(level), offset == bytes.count || bytes[offset] == 32 else { return nil }
        let text = String(decoding: bytes[offset...], as: UTF8.self).trimmingCharacters(in: .whitespaces)
        let content = Array(text.utf8)
        var end = content.count
        while end > 0 && content[end - 1] == 35 {
            end -= 1
        }
        if end < content.count && (end == 0 || content[end - 1] == 32 || content[end - 1] == 9) {
            return .heading(level: level, text: String(decoding: content[..<end], as: UTF8.self)
                .trimmingCharacters(in: .whitespaces))
        }
        return .heading(level: level, text: text)
    }

    func fence(_ line: MarkdownLine) -> MarkdownFence? {
        guard line.indentation <= 3, line.contentOffset < line.bytes.count else { return nil }
        let character = line.bytes[line.contentOffset]
        guard character == 96 || character == 126 else { return nil }
        var offset = line.contentOffset
        while offset < line.bytes.count && line.bytes[offset] == character {
            offset += 1
        }
        let length = offset - line.contentOffset
        guard length >= 3 else { return nil }
        let info = String(decoding: line.bytes[offset...], as: UTF8.self)
        let language = info.split(whereSeparator: { $0.isWhitespace }).first.map(String.init) ?? ""
        return MarkdownFence(character: character, length: length, indentation: line.indentation, language: language)
    }

    func listMarker(_ line: MarkdownLine) -> MarkdownListMarker? {
        guard line.indentation <= 3, line.contentOffset < line.bytes.count else { return nil }
        let bytes = line.bytes
        var offset = line.contentOffset
        let first = bytes[offset]
        if first == 45 || first == 42 || first == 43 {
            offset += 1
            guard offset < bytes.count, bytes[offset] == 32 else { return nil }
            return MarkdownListMarker(ordered: false, start: 1, character: first, indentation: line.indentation,
                                      contentColumn: line.indentation + 2)
        }
        var number = 0
        while offset < bytes.count && (48...57).contains(bytes[offset]) && offset - line.contentOffset < 9 {
            number = number * 10 + Int(bytes[offset] - 48)
            offset += 1
        }
        guard offset > line.contentOffset, offset + 1 < bytes.count,
              bytes[offset] == 46 || bytes[offset] == 41, bytes[offset + 1] == 32 else { return nil }
        return MarkdownListMarker(ordered: true, start: number, character: bytes[offset], indentation: line.indentation,
                                  contentColumn: line.indentation + offset - line.contentOffset + 2)
    }

    func quoteOffset(_ line: MarkdownLine) -> Int? {
        guard line.indentation <= 3, line.contentOffset < line.bytes.count, line.bytes[line.contentOffset] == 62 else {
            return nil
        }
        var offset = line.contentOffset + 1
        if offset < line.bytes.count && line.bytes[offset] == 32 {
            offset += 1
        }
        return offset
    }

    func isRule(_ line: MarkdownLine) -> Bool {
        guard line.indentation <= 3, line.contentOffset < line.bytes.count else { return false }
        let character = line.bytes[line.contentOffset]
        guard character == 45 || character == 42 || character == 95 else { return false }
        var count = 0
        for byte in line.bytes[line.contentOffset...] {
            if byte == character {
                count += 1
            } else if byte != 32 && byte != 9 {
                return false
            }
        }
        return count >= 3
    }

    func alignment(_ cell: String) -> MarkdownAlignment? {
        let bytes = Array(cell.utf8)
        var start = 0
        var end = bytes.count
        if start < end && bytes[start] == 58 { start += 1 }
        if start < end && bytes[end - 1] == 58 { end -= 1 }
        guard start < end, bytes[start..<end].allSatisfy({ $0 == 45 }) else { return nil }
        if bytes.first == 58 && bytes.last == 58 { return .center }
        return bytes.last == 58 ? .trailing : .leading
    }

    func tableCells(_ line: MarkdownLine, emit: (String) -> Void) {
        let bytes = line.bytes
        var runs: [(offset: Int, length: Int)] = []
        var offset = 0
        while offset < bytes.count {
            if bytes[offset] == 96 {
                let start = offset
                while offset < bytes.count && bytes[offset] == 96 { offset += 1 }
                runs.append((start, offset - start))
            } else {
                offset += 1
            }
        }
        var nextRuns: [Int: Int] = [:]
        var latest: [Int: Int] = [:]
        for run in runs.reversed() {
            nextRuns[run.offset] = latest[run.length]
            if run.length > 1 {
                nextRuns[run.offset + 1] = latest[run.length - 1]
            }
            latest[run.length] = run.offset + run.length
        }
        var emitted = false
        var first = true
        var cell: [UInt8] = []
        offset = 0
        while offset < bytes.count {
            if bytes[offset] == 92 && offset + 1 < bytes.count {
                if bytes[offset + 1] == 124 {
                    cell.append(124)
                } else {
                    cell.append(contentsOf: bytes[offset...offset + 1])
                }
                offset += 2
            } else if bytes[offset] == 96, let end = nextRuns[offset] {
                while offset < end {
                    if bytes[offset] == 92 && offset + 1 < end && bytes[offset + 1] == 124 {
                        offset += 1
                    }
                    cell.append(bytes[offset])
                    offset += 1
                }
            } else if bytes[offset] == 96 {
                repeat {
                    cell.append(96)
                    offset += 1
                } while offset < bytes.count && bytes[offset] == 96
            } else if bytes[offset] == 124 {
                let value = String(decoding: cell, as: UTF8.self).trimmingCharacters(in: .whitespaces)
                if !first || !value.isEmpty {
                    emit(value)
                    emitted = true
                }
                first = false
                cell.removeAll(keepingCapacity: true)
                offset += 1
            } else {
                cell.append(bytes[offset])
                offset += 1
            }
        }
        let value = String(decoding: cell, as: UTF8.self).trimmingCharacters(in: .whitespaces)
        if !emitted || !value.isEmpty { emit(value) }
    }
}
