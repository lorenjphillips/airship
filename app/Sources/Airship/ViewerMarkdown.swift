import Foundation

struct ViewerMarkup: Sendable {
    struct Span: Sendable { let range: NSRange; let size: Double; let bold: Bool; let italic: Bool; let code: Bool }
    var text = ""
    var spans: [Span] = []
    static func render(_ source: String) -> ViewerMarkup {
        var result = ViewerMarkup()
        var length = 0
        func add(_ text: String) { result.text += text; length += text.utf16.count }
        func append(_ text: String, size: Double = 13, bold: Bool = false, code: Bool = false) {
            if code {
                let start = length
                add(text)
                result.spans.append(Span(range: NSRange(location: start, length: text.utf16.count), size: size, bold: bold, italic: false, code: true))
            } else if let parsed = try? AttributedString(markdown: text, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)) {
                for run in parsed.runs {
                    let value = String(parsed[run.range].characters)
                    let start = length
                    add(value)
                    let intent = run.inlinePresentationIntent ?? []
                    result.spans.append(Span(range: NSRange(location: start, length: value.utf16.count), size: size, bold: bold || intent.contains(.stronglyEmphasized), italic: intent.contains(.emphasized), code: intent.contains(.code)))
                }
            } else { add(text) }
        }
        func blocks(_ values: [MarkdownBlock], depth: Int = 0) {
            guard depth < 12 else { return }
            for block in values {
                switch block {
                case .heading(let level, let text): append(text, size: Double(max(14, 26 - level * 2)), bold: true)
                case .paragraph(let text): append(text)
                case .code(_, let text), .source(let text): append(text, size: 12, code: true)
                case .list(let ordered, let start, let items):
                    for (index, item) in items.enumerated() {
                        append(ordered ? "\(start + index). " : "• ")
                        blocks(item, depth: depth + 1)
                    }
                case .quote(let children): append("│ "); blocks(children, depth: depth + 1)
                case .table(let header, _, let rows):
                    append(header.joined(separator: "   |   "), bold: true); add("\n")
                    for row in rows { append(row.joined(separator: "   |   ")); add("\n") }
                case .rule: append("────────────")
                }
                add(depth > 0 ? "\n" : "\n\n")
            }
        }
        blocks(MarkdownDocument.parse(source).blocks)
        return result
    }
}
