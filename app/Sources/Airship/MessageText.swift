import SwiftUI
import AppKit

struct MarkdownStyle: Hashable {
    var tone = "text"
    let theme = ThemeState.shared.revision
    let zoom = ZoomState.shared.level
}

enum MessageContent {
    case attributed(NSAttributedString)
    case markdown(PreparedMarkdown, MarkdownStyle)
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
        let style: MarkdownStyle
    }
    private static var blocks: [BlockKey: NSAttributedString] = [:]
    private static var blockOrder: [BlockKey] = []
    private static var blockCost = 0

    static func markdown(_ document: MarkdownDocument, style: MarkdownStyle = MarkdownStyle()) -> NSAttributedString {
        let output = NSMutableAttributedString()
        for block in document.blocks {
            let key = BlockKey(block: block, style: style)
            let rendered: NSAttributedString
            if let cached = blocks[key] { rendered = cached }
            else {
                let renderer = MarkdownRenderer(color: P.nsColor(style.tone))
                renderer.render([block], indent: 0, containers: [], tight: false)
                rendered = renderer.finish()
                blocks[key] = rendered; blockOrder.append(key); blockCost += rendered.length
                while blockOrder.count > 800 || blockCost > 1_048_576 {
                    if let old = blocks.removeValue(forKey: blockOrder.removeFirst()) { blockCost -= old.length }
                }
            }
            output.append(rendered)
        }
        trim(output)
        return output
    }

    private static func trim(_ output: NSMutableAttributedString) {
        let text = output.string as NSString
        var end = text.length
        while end > 0, text.character(at: end - 1) == 10 { end -= 1 }
        let tail = NSRange(location: end, length: text.length - end), whole = NSRange(location: 0, length: text.length)
        output.enumerateAttribute(.airshipCode, in: tail) { value, range, _ in
            guard value != nil else { return }
            var block = NSRange()
            _ = output.attribute(.airshipCode, at: range.location, longestEffectiveRange: &block, in: whole)
            if block.location >= tail.location { end = min(block.location + 2, text.length) }
        }
        output.deleteCharacters(in: NSRange(location: end, length: text.length - end))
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

    func finish() -> NSAttributedString { output }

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
            var chip = false
            if let intent = run.inlinePresentationIntent {
                if intent.contains(.code) {
                    attributes[.font] = NSFont.monospacedSystemFont(ofSize: base.pointSize, weight: .regular)
                    attributes[.airshipChip] = P.nsColor("codeChip")
                    chip = !piece.isEmpty
                } else {
                    attributes[.font] = font(base, bold: intent.contains(.stronglyEmphasized), italic: intent.contains(.emphasized))
                }
                if intent.contains(.strikethrough) { attributes[.strikethroughStyle] = NSUnderlineStyle.single.rawValue }
            }
            if let link = run.link { attributes[.link] = link }
            if chip { space(result, CodeStyle.chipPad + CodeStyle.chipGap) }
            result.append(NSAttributedString(string: piece, attributes: attributes))
            if chip { space(result, CodeStyle.chipPad + CodeStyle.chipGap) }
        }
        return result
    }

    private func space(_ text: NSMutableAttributedString, _ amount: CGFloat) {
        guard text.length > 0 else { return }
        text.addAttribute(.kern, value: amount, range: (text.string as NSString).rangeOfComposedCharacterSequence(at: text.length - 1))
    }

    private func paragraph(_ content: NSAttributedString, _ style: NSParagraphStyle) {
        let line = NSMutableAttributedString(attributedString: content)
        line.append(NSAttributedString(string: "\n", attributes: line.length > 0 ? line.attributes(at: line.length - 1, effectiveRange: nil) : [.font: body]))
        line.removeAttribute(.airshipChip, range: NSRange(location: line.length - 1, length: 1))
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
            case .source(let text):
                let literal = NSAttributedString(string: text, attributes: [.font: CodeStyle.font, .foregroundColor: color])
                paragraph(literal, style(indent: indent, spacing: spacing, containers: containers))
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
        let info = CodeBlockInfo(language: language, text: text, indent: indent)
        let frame = NSMutableParagraphStyle()
        frame.minimumLineHeight = CodeStyle.top(language) + CodeStyle.edge
        frame.maximumLineHeight = frame.minimumLineHeight
        frame.textBlocks = containers
        let ink = P.nsColor("text")
        output.append(NSAttributedString(string: "\n", attributes: [.font: CodeStyle.font, .foregroundColor: ink, .paragraphStyle: frame, .airshipCode: info]))
        var attributes = CodeStyle.attributes(color: ink, indent: indent + CodeStyle.side, containers: containers)
        attributes[.airshipCode] = info
        output.append(NSAttributedString(string: text + "\n", attributes: attributes))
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

struct MessageText: NSViewRepresentable {
    @Environment(ConversationFind.self) private var find: ConversationFind?
    let content: MessageContent
    var query = ""
    var active: FeedMatch?
    var hugs = false
    var lines = 0

    func makeNSView(context: Context) -> MessageTextView { MessageTextView.make() }

    func updateNSView(_ view: MessageTextView, context: Context) {
        view.show(content)
        view.limit(lines)
        view.highlight(query, active: active?.ordinal)
        view.match = active
        if active != nil { find?.activeText = view }
    }

    func sizeThatFits(_ proposal: ProposedViewSize, nsView: MessageTextView, context: Context) -> CGSize? {
        guard let width = proposal.width, width.isFinite, width > 0 else { return nil }
        let height = nsView.height(for: width)
        return CGSize(width: hugs ? min(width, nsView.naturalWidth) : width, height: height)
    }
}

final class MessageTextView: NSTextView, NSTextViewDelegate {
    private var rendered: (markdown: PreparedMarkdown, style: MarkdownStyle)?
    private var shown: NSAttributedString?
    fileprivate var match: FeedMatch?
    private var activeRange: NSRange?
    private var measured: (width: CGFloat, height: CGFloat)?
    private(set) var naturalWidth: CGFloat = 0
    private var marked: (query: String, active: Int?)?
    private(set) var codeViews: [CodeBlockView] = []
    private var codeRanges: [NSRange] = []

    static func make() -> MessageTextView {
        let storage = NSTextStorage(), layout = ChipLayoutManager()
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

    func show(_ content: MessageContent) {
        switch content {
        case .attributed(let text):
            show(text)
        case .markdown(let markdown, let style):
            guard rendered?.markdown !== markdown || rendered?.style != style else { return }
            show(MessageRender.markdown(markdown.document, style: style))
            rendered = (markdown, style)
        }
    }

    func show(_ text: NSAttributedString) {
        guard shown !== text else { return }
        rendered = nil
        activeRange = nil
        shown = text
        measured = nil
        marked = nil
        textStorage?.setAttributedString(text)
        var found: [(range: NSRange, info: CodeBlockInfo)] = []
        text.enumerateAttribute(.airshipCode, in: NSRange(location: 0, length: text.length)) { value, range, _ in
            if let info = value as? CodeBlockInfo { found.append((range, info)) }
        }
        codeRanges = found.map(\.range)
        layoutManager?.removeTemporaryAttribute(.foregroundColor, forCharacterRange: NSRange(location: 0, length: text.length))
        for range in codeRanges { layoutManager?.addTemporaryAttribute(.foregroundColor, value: NSColor.clear, forCharacterRange: range) }
        while codeViews.count > found.count { codeViews.removeLast().removeFromSuperview() }
        while codeViews.count < found.count {
            let view = CodeBlockView(frame: .zero)
            addSubview(view)
            codeViews.append(view)
        }
        for (view, entry) in zip(codeViews, found) { view.configure(entry.info) }
        mirrorSelection()
        placeCode()
    }

    func limit(_ lines: Int) {
        guard let textContainer, textContainer.maximumNumberOfLines != lines else { return }
        textContainer.maximumNumberOfLines = lines
        textContainer.lineBreakMode = lines > 0 ? .byTruncatingTail : .byWordWrapping
        measured = nil
        invalidateIntrinsicContentSize()
        placeCode()
    }

    private func placeCode() {
        guard !codeViews.isEmpty, bounds.width > 0, let textStorage else { return }
        for (view, range) in zip(codeViews, codeRanges) where NSMaxRange(range) <= textStorage.length {
            let placed = lineRect(for: range)
            view.isHidden = placed == nil
            guard var frame = placed else { continue }
            let indent = view.info?.indent ?? 0
            frame.origin.x += indent
            frame.size.width = max(0, frame.width - indent)
            if view.frame != frame { view.frame = frame }
        }
    }

    private func mirrorSelection() {
        let selected = selectedRange()
        for (view, block) in zip(codeViews, codeRanges) { view.mirrorSelection(selected, block: block) }
    }

    override func setSelectedRanges(_ ranges: [NSValue], affinity: NSSelectionAffinity, stillSelecting: Bool) {
        super.setSelectedRanges(ranges, affinity: affinity, stillSelecting: stillSelecting)
        mirrorSelection()
    }

    override func accessibilityChildren() -> [Any]? {
        (super.accessibilityChildren() ?? []) + NSAccessibility.unignoredChildren(from: codeViews.map(\.copy))
    }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        placeCode()
    }

    override func layout() {
        super.layout()
        placeCode()
    }

    func height(for width: CGFloat) -> CGFloat {
        if let measured, measured.width == width { return measured.height }
        guard let textContainer, let layoutManager else { return 0 }
        let inner = max(1, width - 2 * textContainerInset.width)
        if textContainer.size.width != inner { textContainer.size = NSSize(width: inner, height: .greatestFiniteMagnitude) }
        layoutManager.ensureLayout(for: textContainer)
        let used = layoutManager.usedRect(for: textContainer)
        let endsInBlankCode = textContainer.maximumNumberOfLines == 0 && textStorage.map { $0.length > 0 && $0.string.hasSuffix("\n") && $0.attribute(.airshipCode, at: $0.length - 1, effectiveRange: nil) != nil } ?? false
        let height = ceil(endsInBlankCode ? layoutManager.extraLineFragmentRect.minY : used.height)
        naturalWidth = ceil(used.maxX) + 2 * textContainerInset.width + 1
        measured = (width, height)
        return height
    }

    func highlight(_ query: String, active: Int?) {
        guard marked?.query != query || marked?.active != active, let layoutManager, let textStorage else { return }
        marked = (query, active)
        activeRange = nil
        let whole = NSRange(location: 0, length: textStorage.length)
        layoutManager.removeTemporaryAttribute(.backgroundColor, forCharacterRange: whole)
        layoutManager.removeTemporaryAttribute(.underlineStyle, forCharacterRange: whole)
        var hits = FindText.ranges(textStorage.string, query)[...], ordinal = 0
        func take(before end: Int) -> [FindMark] {
            var marks: [FindMark] = []
            while let range = hits.first, range.location < end {
                let mark = FindMark(range: range, active: ordinal == active)
                if mark.active { activeRange = range }
                layoutManager.addTemporaryAttributes(mark.attributes, forCharacterRange: range)
                marks.append(mark)
                hits.removeFirst()
                ordinal += 1
            }
            return marks
        }
        for (view, block) in zip(codeViews, codeRanges) {
            _ = take(before: block.location)
            let language = FindText.ranges(view.info?.language ?? "", query).map { range in
                defer { ordinal += 1 }
                if ordinal == active { activeRange = NSRange(location: block.location, length: 1) }
                return FindMark(range: range, active: ordinal == active)
            }
            let code = take(before: NSMaxRange(block)).map { FindMark(range: NSRange(location: $0.range.location - block.location - 1, length: $0.range.length), active: $0.active) }
            view.highlight(code, language: language)
        }
        _ = take(before: whole.length)
    }

    func lineRect(for match: FeedMatch, query: String) -> NSRect? {
        guard self.match == match, marked?.query == query, let activeRange,
              bounds.width > 0, bounds.height > 0 else { return nil }
        return lineRect(for: activeRange)
    }

    private func lineRect(for range: NSRange) -> NSRect? {
        guard let layoutManager, let textContainer else { return nil }
        var glyphs = layoutManager.glyphRange(forCharacterRange: range, actualCharacterRange: nil)
        if textContainer.maximumNumberOfLines > 0 { glyphs = NSIntersectionRange(glyphs, layoutManager.glyphRange(for: textContainer)) }
        guard glyphs.length > 0, layoutManager.textContainer(forGlyphAt: glyphs.location, effectiveRange: nil) === textContainer else { return nil }
        let first = layoutManager.lineFragmentRect(forGlyphAt: glyphs.location, effectiveRange: nil)
        let last = layoutManager.lineFragmentRect(forGlyphAt: NSMaxRange(glyphs) - 1, effectiveRange: nil)
        return NSRect(x: first.minX + textContainerOrigin.x, y: first.minY + textContainerOrigin.y,
                      width: first.width, height: last.maxY - first.minY)
    }

    override func resignFirstResponder() -> Bool {
        let result = super.resignFirstResponder()
        if result, selectedRange().length > 0 { setSelectedRange(NSRange(location: selectedRange().location, length: 0)) }
        return result
    }

    override func scrollWheel(with event: NSEvent) { nextResponder?.scrollWheel(with: event) }
}
