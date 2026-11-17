import SwiftUI
import AppKit

extension NSAttributedString.Key {
    static let airshipCopy = NSAttributedString.Key("party.airship.copy")
}

@MainActor enum MessageRender {
    private static let cache: NSCache<NSString, NSAttributedString> = {
        let cache = NSCache<NSString, NSAttributedString>()
        cache.countLimit = 800
        return cache
    }()

    private static func cached(_ kind: String, _ text: String, _ tone: String, build: () -> NSAttributedString) -> NSAttributedString {
        let key = "\(kind)|\(tone)|\(ThemeState.shared.revision)|\(ZoomState.shared.level)|\(text.utf8.count)|\(text.hashValue)" as NSString
        if let found = cache.object(forKey: key) { return found }
        let built = build()
        cache.setObject(built, forKey: key)
        return built
    }

    private struct BlockKey: Hashable {
        let block: MarkdownBlock
        let style: String
    }
    private static var blocks: [BlockKey: NSAttributedString] = [:]
    private static var blockOrder: [BlockKey] = []
    private static var blockCost = 0

    static func markdown(_ document: MarkdownDocument, source: String, tone: String = "text") -> NSAttributedString {
        let output = NSMutableAttributedString()
        let style = "\(tone)|\(ThemeState.shared.revision)|\(ZoomState.shared.level)"
        for block in document.blocks {
            let key = BlockKey(block: block, style: style)
            let rendered: NSAttributedString
            if let cached = blocks[key] { rendered = cached }
            else {
                let renderer = MarkdownRenderer(color: P.nsColor(tone))
                renderer.render([block], indent: 0, containers: [], tight: false)
                rendered = renderer.finish(trim: false)
                blocks[key] = rendered; blockOrder.append(key); blockCost += rendered.length
                while blockOrder.count > 800 || blockCost > 1_048_576 {
                    if let old = blocks.removeValue(forKey: blockOrder.removeFirst()) { blockCost -= old.length }
                }
            }
            output.append(rendered)
        }
        while output.string.hasSuffix("\n") { output.deleteCharacters(in: NSRange(location: output.length - 1, length: 1)) }
        return output
    }

    static func plain(_ text: String, size: CGFloat = 14, mono: Bool = false, tone: String = "text") -> NSAttributedString {
        cached(mono ? "mono\(size)" : "plain\(size)", text, tone) {
            let style = NSMutableParagraphStyle()
            style.lineSpacing = mono ? 0 : Space.scaled(4)
            let font = mono ? NSFont.monospacedSystemFont(ofSize: Space.scaled(size), weight: .regular) : NSFont.systemFont(ofSize: Space.scaled(size))
            return NSAttributedString(string: text, attributes: [.font: font, .foregroundColor: P.nsColor(tone), .paragraphStyle: style])
        }
    }

    static func diff(_ lines: [String], source: String) -> NSAttributedString {
        cached("diff", source, "text2") {
            let font = NSFont.monospacedSystemFont(ofSize: Space.scaled(11), weight: .regular)
            let output = NSMutableAttributedString()
            for (index, line) in lines.enumerated() {
                let added = line.hasPrefix("+") && !line.hasPrefix("+++"), removed = line.hasPrefix("-") && !line.hasPrefix("---")
                var attributes: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: P.nsColor(added ? "okFg" : removed ? "badFg" : "text2")]
                if added || removed { attributes[.backgroundColor] = P.nsColor(added ? "okSoft" : "badSoft") }
                output.append(NSAttributedString(string: (line.isEmpty ? " " : line) + (index == lines.count - 1 ? "" : "\n"), attributes: attributes))
            }
            return output
        }
    }
}

@MainActor struct MarkdownRenderer {
    let color: NSColor
    private let output: NSMutableAttributedString
    private let size = Space.scaled(14)
    private var body: NSFont { .systemFont(ofSize: size) }

    init(color: NSColor) {
        self.color = color
        output = NSMutableAttributedString()
    }

    func finish(trim: Bool = true) -> NSAttributedString {
        while trim && output.string.hasSuffix("\n") { output.deleteCharacters(in: NSRange(location: output.length - 1, length: 1)) }
        return output
    }

    private func style(indent: CGFloat, first: CGFloat? = nil, spacing: CGFloat, containers: [NSTextBlock], alignment: NSTextAlignment = .natural) -> NSMutableParagraphStyle {
        let style = NSMutableParagraphStyle()
        style.headIndent = indent
        style.firstLineHeadIndent = first ?? indent
        style.paragraphSpacing = spacing
        style.lineSpacing = Space.scaled(4)
        style.textBlocks = containers
        style.alignment = alignment
        if let first, first != indent { style.tabStops = [NSTextTab(textAlignment: .left, location: indent)] }
        return style
    }

    private func font(_ base: NSFont, bold: Bool, italic: Bool) -> NSFont {
        var traits: NSFontDescriptor.SymbolicTraits = base.fontDescriptor.symbolicTraits
        if bold { traits.insert(.bold) }
        if italic { traits.insert(.italic) }
        return NSFont(descriptor: base.fontDescriptor.withSymbolicTraits(traits), size: base.pointSize) ?? base
    }

    private func inline(_ text: String, font base: NSFont, color: NSColor) -> NSMutableAttributedString {
        let result = NSMutableAttributedString()
        let options = AttributedString.MarkdownParsingOptions(interpretedSyntax: .inlineOnlyPreservingWhitespace, failurePolicy: .returnPartiallyParsedIfPossible)
        guard let parsed = try? AttributedString(markdown: text, options: options) else {
            return NSMutableAttributedString(string: text.replacingOccurrences(of: "\n", with: "\u{2028}"), attributes: [.font: base, .foregroundColor: color])
        }
        for run in parsed.runs {
            let piece = String(parsed[run.range].characters).replacingOccurrences(of: "\n", with: "\u{2028}")
            var attributes: [NSAttributedString.Key: Any] = [.font: base, .foregroundColor: color]
            if let intent = run.inlinePresentationIntent {
                if intent.contains(.code) {
                    attributes[.font] = NSFont.monospacedSystemFont(ofSize: base.pointSize - 1, weight: .regular)
                    attributes[.backgroundColor] = P.nsColor("inset")
                } else {
                    attributes[.font] = font(base, bold: intent.contains(.stronglyEmphasized), italic: intent.contains(.emphasized))
                }
                if intent.contains(.strikethrough) { attributes[.strikethroughStyle] = NSUnderlineStyle.single.rawValue }
            }
            if let link = run.link { attributes[.link] = link }
            result.append(NSAttributedString(string: piece, attributes: attributes))
        }
        return result
    }

    private func paragraph(_ content: NSAttributedString, _ style: NSParagraphStyle) {
        let line = NSMutableAttributedString(attributedString: content)
        line.append(NSAttributedString(string: "\n", attributes: line.length > 0 ? line.attributes(at: line.length - 1, effectiveRange: nil) : [.font: body]))
        line.addAttribute(.paragraphStyle, value: style, range: NSRange(location: 0, length: line.length))
        output.append(line)
    }

    private func box(indent: CGFloat) -> NSTextTableBlock {
        let table = NSTextTable()
        table.numberOfColumns = 1
        table.layoutAlgorithm = .automaticLayoutAlgorithm
        let block = NSTextTableBlock(table: table, startingRow: 0, rowSpan: 1, startingColumn: 0, columnSpan: 1)
        if indent > 0 { block.setWidth(indent, type: .absoluteValueType, for: .margin, edge: .minX) }
        return block
    }

    func render(_ blocks: [MarkdownBlock], indent: CGFloat, containers: [NSTextBlock], tight: Bool) {
        let spacing = Space.scaled(tight ? 4 : 10)
        for block in blocks {
            switch block {
            case .paragraph(let text):
                paragraph(inline(text, font: body, color: color), style(indent: indent, spacing: spacing, containers: containers))
            case .heading(let level, let text):
                let sizes: [CGFloat] = [21, 17, 15]
                let heading = NSFont.systemFont(ofSize: Space.scaled(level <= sizes.count ? sizes[max(0, level - 1)] : 14), weight: .semibold)
                let headingStyle = style(indent: indent, spacing: spacing, containers: containers)
                headingStyle.paragraphSpacingBefore = output.length == 0 ? 0 : Space.scaled(6)
                paragraph(inline(text, font: heading, color: color), headingStyle)
            case .code(let language, let text):
                code(language: language, text: text, indent: indent, containers: containers)
            case .list(let ordered, let start, let items):
                let gutter = Space.scaled(ordered ? 26 : 18)
                for (offset, item) in items.enumerated() {
                    let marker = ordered ? "\(start + offset)." : "•"
                    var rest = item[...]
                    let lead = NSMutableAttributedString(string: marker + "\t", attributes: [.font: body, .foregroundColor: P.nsColor("text2")])
                    if case .paragraph(let text)? = item.first {
                        lead.append(inline(text, font: body, color: color))
                        rest = item.dropFirst()
                    }
                    paragraph(lead, style(indent: indent + gutter, first: indent, spacing: Space.scaled(4), containers: containers))
                    render(Array(rest), indent: indent + gutter, containers: containers, tight: true)
                }
                bump(spacing)
            case .quote(let inner):
                let bar = box(indent: indent)
                bar.setBorderColor(P.nsColor("borderStrong"), for: .minX)
                bar.setWidth(Space.scaled(3), type: .absoluteValueType, for: .border, edge: .minX)
                bar.setWidth(Space.scaled(10), type: .absoluteValueType, for: .padding, edge: .minX)
                MarkdownRenderer(color: P.nsColor("text2"), output: output).render(inner, indent: 0, containers: containers + [bar], tight: tight)
                bump(spacing)
            case .table(let header, let alignments, let rows):
                table(header: header, alignments: alignments, rows: rows, containers: containers)
            case .rule:
                let line = box(indent: indent)
                line.setBorderColor(P.nsColor("border"), for: .minY)
                line.setWidth(1, type: .absoluteValueType, for: .border, edge: .minY)
                let ruleStyle = style(indent: 0, spacing: spacing, containers: containers + [line])
                ruleStyle.maximumLineHeight = 2
                paragraph(NSAttributedString(string: "\u{00A0}", attributes: [.font: NSFont.systemFont(ofSize: 2), .foregroundColor: NSColor.clear]), ruleStyle)
            }
        }
    }

    private init(color: NSColor, output: NSMutableAttributedString) {
        self.color = color
        self.output = output
    }

    private func bump(_ spacing: CGFloat) {
        guard output.length > 0 else { return }
        let range = (output.string as NSString).paragraphRange(for: NSRange(location: output.length - 1, length: 0))
        guard let current = output.attribute(.paragraphStyle, at: range.location, effectiveRange: nil) as? NSParagraphStyle,
              let copy = current.mutableCopy() as? NSMutableParagraphStyle else { return }
        copy.paragraphSpacing = max(copy.paragraphSpacing, spacing)
        output.addAttribute(.paragraphStyle, value: copy, range: range)
    }

    private func code(language: String, text: String, indent: CGFloat, containers: [NSTextBlock]) {
        let table = NSTextTable()
        table.numberOfColumns = 1
        table.layoutAlgorithm = .automaticLayoutAlgorithm
        let block = RoundedTextBlock(table: table, startingRow: 0, rowSpan: 1, startingColumn: 0, columnSpan: 1)
        if indent > 0 { block.setWidth(indent, type: .absoluteValueType, for: .margin, edge: .minX) }
        block.backgroundColor = P.nsColor("surface")
        block.setBorderColor(P.nsColor("border"))
        block.setWidth(1, type: .absoluteValueType, for: .border)
        block.setWidth(Space.scaled(12), type: .absoluteValueType, for: .padding)
        let caption = NSFont.systemFont(ofSize: Space.scaled(11))
        let header = NSMutableAttributedString(string: language.isEmpty ? "code" : language, attributes: [.font: caption, .foregroundColor: P.nsColor("text3")])
        header.append(NSAttributedString(string: "    ", attributes: [.font: caption]))
        header.append(NSAttributedString(string: "Copy", attributes: [.font: caption, .foregroundColor: P.nsColor("accentText"), .airshipCopy: text, .cursor: NSCursor.pointingHand]))
        let headerStyle = style(indent: 0, spacing: Space.scaled(6), containers: containers + [block])
        paragraph(header, headerStyle)
        let mono = NSFont.monospacedSystemFont(ofSize: Space.scaled(12), weight: .regular)
        let lines = text.components(separatedBy: "\n")
        for (offset, line) in lines.enumerated() {
            let lineStyle = style(indent: 0, spacing: 0, containers: containers + [block])
            lineStyle.lineSpacing = Space.scaled(2)
            paragraph(NSAttributedString(string: line.isEmpty && offset < lines.count - 1 ? " " : line, attributes: [.font: mono, .foregroundColor: P.nsColor("text")]), lineStyle)
        }
        spacer()
    }

    private func spacer() {
        let gap = NSMutableParagraphStyle()
        gap.maximumLineHeight = Space.scaled(8)
        gap.minimumLineHeight = Space.scaled(8)
        output.append(NSAttributedString(string: "\n", attributes: [.font: NSFont.systemFont(ofSize: 2), .paragraphStyle: gap]))
    }

    private func table(header: [String], alignments: [MarkdownAlignment], rows: [[String]], containers: [NSTextBlock]) {
        let table = NSTextTable()
        table.numberOfColumns = max(1, header.count)
        table.layoutAlgorithm = .automaticLayoutAlgorithm
        table.collapsesBorders = true
        table.hidesEmptyCells = false
        let heading = NSFont.systemFont(ofSize: size - 1, weight: .semibold), cell = NSFont.systemFont(ofSize: size - 1)
        for (row, cells) in ([header] + rows).enumerated() {
            for column in 0..<table.numberOfColumns {
                let block = NSTextTableBlock(table: table, startingRow: row, rowSpan: 1, startingColumn: column, columnSpan: 1)
                block.setBorderColor(P.nsColor("border"))
                block.setWidth(1, type: .absoluteValueType, for: .border)
                block.setWidth(Space.scaled(6), type: .absoluteValueType, for: .padding)
                if row == 0 { block.backgroundColor = P.nsColor("inset") }
                let alignment: NSTextAlignment = column < alignments.count ? (alignments[column] == .center ? .center : alignments[column] == .trailing ? .right : .left) : .left
                let cellStyle = style(indent: 0, spacing: 0, containers: containers + [block], alignment: alignment)
                cellStyle.lineSpacing = Space.scaled(2)
                paragraph(inline(column < cells.count ? cells[column] : "", font: row == 0 ? heading : cell, color: color), cellStyle)
            }
        }
        spacer()
    }
}

final class RoundedTextBlock: NSTextTableBlock {
    #if compiler(>=6.2)
    override func drawBackground(withFrame frame: NSRect, in controlView: NSView?, characterRange: NSRange, layoutManager: NSLayoutManager) {
        drawRounded(frame)
    }
    #else
    override func drawBackground(withFrame frame: NSRect, in controlView: NSView, characterRange: NSRange, layoutManager: NSLayoutManager) {
        drawRounded(frame)
    }
    #endif

    private func drawRounded(_ frame: NSRect) {
        let path = NSBezierPath(roundedRect: frame.insetBy(dx: 0.5, dy: 0.5), xRadius: Radius.r3, yRadius: Radius.r3)
        if let backgroundColor { backgroundColor.setFill(); path.fill() }
        if let border = borderColor(for: .minX) { border.setStroke(); path.lineWidth = 1; path.stroke() }
    }
}

struct MessageText: NSViewRepresentable {
    let text: NSAttributedString
    var query = ""
    var active: Int?
    var hugs = false

    func makeNSView(context: Context) -> MessageTextView {
        let storage = NSTextStorage(), layout = NSLayoutManager()
        let container = NSTextContainer(size: NSSize(width: 0, height: CGFloat.greatestFiniteMagnitude))
        container.widthTracksTextView = true
        container.lineFragmentPadding = 0
        layout.addTextContainer(container)
        storage.addLayoutManager(layout)
        let view = MessageTextView(frame: .zero, textContainer: container)
        view.isEditable = false
        view.isSelectable = true
        view.drawsBackground = false
        view.textContainerInset = NSSize(width: 1, height: 0)
        view.isVerticallyResizable = false
        view.isHorizontallyResizable = false
        view.isAutomaticLinkDetectionEnabled = false
        view.allowsUndo = false
        view.delegate = view
        view.linkTextAttributes = [.foregroundColor: P.nsColor("accentText"), .cursor: NSCursor.pointingHand]
        view.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        return view
    }

    func updateNSView(_ view: MessageTextView, context: Context) {
        view.show(text)
        view.highlight(query, active: active)
    }

    func sizeThatFits(_ proposal: ProposedViewSize, nsView: MessageTextView, context: Context) -> CGSize? {
        guard let width = proposal.width, width.isFinite, width > 0 else { return nil }
        let height = nsView.height(for: width)
        return CGSize(width: hugs ? min(width, nsView.naturalWidth) : width, height: height)
    }
}

final class MessageTextView: NSTextView, NSTextViewDelegate {
    private var shown: NSAttributedString?
    private var measured: (width: CGFloat, height: CGFloat)?
    private(set) var naturalWidth: CGFloat = 0
    private var marked: (query: String, active: Int?) = ("", nil)

    func show(_ text: NSAttributedString) {
        guard shown !== text else { return }
        shown = text
        measured = nil
        marked = ("", nil)
        textStorage?.setAttributedString(text)
    }

    func height(for width: CGFloat) -> CGFloat {
        if let measured, measured.width == width { return measured.height }
        guard let textContainer, let layoutManager else { return 0 }
        let inner = max(1, width - 2 * textContainerInset.width)
        if textContainer.size.width != inner { textContainer.size = NSSize(width: inner, height: .greatestFiniteMagnitude) }
        layoutManager.ensureLayout(for: textContainer)
        let used = layoutManager.usedRect(for: textContainer)
        let height = ceil(used.height)
        naturalWidth = ceil(used.maxX) + 2 * textContainerInset.width + 1
        measured = (width, height)
        return height
    }

    func highlight(_ query: String, active: Int?) {
        guard marked.query != query || marked.active != active, let layoutManager, let textStorage else { return }
        marked = (query, active)
        let whole = NSRange(location: 0, length: textStorage.length)
        layoutManager.removeTemporaryAttribute(.backgroundColor, forCharacterRange: whole)
        layoutManager.removeTemporaryAttribute(.underlineStyle, forCharacterRange: whole)
        for (ordinal, range) in FindText.ranges(textStorage.string, query).enumerated() {
            layoutManager.addTemporaryAttribute(.backgroundColor, value: P.nsColor("accentSoft"), forCharacterRange: range)
            layoutManager.addTemporaryAttribute(.underlineStyle, value: (ordinal == active ? NSUnderlineStyle.double : .single).rawValue, forCharacterRange: range)
        }
    }

    override func resignFirstResponder() -> Bool {
        let result = super.resignFirstResponder()
        if result, selectedRange().length > 0 { setSelectedRange(NSRange(location: selectedRange().location, length: 0)) }
        return result
    }

    override func mouseDown(with event: NSEvent) {
        let point = convert(event.locationInWindow, from: nil)
        if let textStorage, textStorage.length > 0 {
            let index = characterIndexForInsertion(at: point)
            if index < textStorage.length, let code = textStorage.attribute(.airshipCopy, at: index, effectiveRange: nil) as? String {
                copyText(code)
                return
            }
        }
        super.mouseDown(with: event)
    }

    override func scrollWheel(with event: NSEvent) { nextResponder?.scrollWheel(with: event) }
}
