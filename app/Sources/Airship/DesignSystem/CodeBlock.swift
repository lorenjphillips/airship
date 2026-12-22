import AppKit

extension NSAttributedString.Key {
    static let airshipChip = NSAttributedString.Key("party.airship.chip")
    static let airshipCode = NSAttributedString.Key("party.airship.code")
}

enum CodeStyle {
    static var font: NSFont { .monospacedSystemFont(ofSize: Space.scaled(12.5), weight: .regular) }
    static var line: CGFloat { ceil(Space.scaled(19)) }
    static var header: CGFloat { ceil(Space.scaled(28)) }
    static var side: CGFloat { Space.scaled(12) }
    static var edge: CGFloat { ceil(Space.scaled(10)) }
    static var chipPad: CGFloat { Space.scaled(3.5) }
    static var chipGap: CGFloat { Space.scaled(1.5) }
    static var chipRadius: CGFloat { Space.scaled(4.5) }

    static func top(_ language: String) -> CGFloat { language.isEmpty ? edge : header }

    static func attributes(color: NSColor, indent: CGFloat = 0, containers: [NSTextBlock] = []) -> [NSAttributedString.Key: Any] {
        let font = font
        let style = NSMutableParagraphStyle()
        style.minimumLineHeight = line
        style.maximumLineHeight = line
        style.headIndent = indent
        style.firstLineHeadIndent = indent
        style.lineBreakMode = .byClipping
        style.textBlocks = containers
        let natural = ceil(font.ascender - font.descender + font.leading)
        return [.font: font, .foregroundColor: color, .paragraphStyle: style, .baselineOffset: max(0, floor((line - natural) / 2))]
    }
}

final class CodeBlockInfo: NSObject {
    let language: String
    let text: String
    let indent: CGFloat

    init(language: String, text: String, indent: CGFloat) {
        self.language = language
        self.text = text
        self.indent = indent
    }
}

struct FindMark {
    let range: NSRange
    let active: Bool

    var attributes: [NSAttributedString.Key: Any] {
        [.backgroundColor: P.nsColor("accentSoft"), .underlineStyle: (active ? NSUnderlineStyle.double : .single).rawValue]
    }
}

final class ChipLayoutManager: NSLayoutManager {
    override func drawBackground(forGlyphRange glyphsToShow: NSRange, at origin: NSPoint) {
        super.drawBackground(forGlyphRange: glyphsToShow, at: origin)
        guard let textStorage, glyphsToShow.length > 0 else { return }
        let whole = NSRange(location: 0, length: textStorage.length)
        let shown = characterRange(forGlyphRange: glyphsToShow, actualGlyphRange: nil)
        var cursor = shown.location
        while cursor < min(NSMaxRange(shown), whole.length) {
            var run = NSRange(location: cursor, length: 1)
            let fill = textStorage.attribute(.airshipChip, at: cursor, longestEffectiveRange: &run, in: whole) as? NSColor
            if let fill, run.length > 0 { drawChip(run, fill: fill, origin: origin) }
            cursor = max(cursor + 1, NSMaxRange(run))
        }
    }

    private func drawChip(_ run: NSRange, fill: NSColor, origin: NSPoint) {
        guard let font = textStorage?.attribute(.font, at: run.location, effectiveRange: nil) as? NSFont else { return }
        let glyphs = glyphRange(forCharacterRange: run, actualCharacterRange: nil)
        let pad = CodeStyle.chipPad, gap = CodeStyle.chipGap, radius = CodeStyle.chipRadius
        let rise = font.capHeight + font.pointSize * 0.3, drop = font.pointSize * 0.36
        fill.setFill()
        enumerateLineFragments(forGlyphRange: glyphs) { fragment, _, container, lineGlyphs, _ in
            let part = NSIntersectionRange(lineGlyphs, glyphs)
            guard part.length > 0 else { return }
            let bounds = self.boundingRect(forGlyphRange: part, in: container)
            let baseline = fragment.minY + self.location(forGlyphAt: part.location).y
            let starts = part.location == glyphs.location, ends = NSMaxRange(part) == NSMaxRange(glyphs)
            let minX = starts ? max(bounds.minX - pad, fragment.minX - 1) : bounds.minX
            let maxX = min(ends ? bounds.maxX - gap : bounds.maxX + pad, fragment.maxX)
            guard maxX > minX else { return }
            let chip = NSRect(x: minX + origin.x, y: baseline - rise + origin.y, width: maxX - minX, height: rise + drop)
            NSBezierPath(roundedRect: chip, xRadius: radius, yRadius: radius).fill()
        }
    }
}

final class CodeScrollView: NSScrollView {
    private var horizontal: Bool?
    private var held: [NSEvent] = []

    override func scrollWheel(with event: NSEvent) {
        let sideways = overflows && abs(event.scrollingDeltaX) > abs(event.scrollingDeltaY)
        if event.phase.isEmpty && event.momentumPhase.isEmpty { return deliver(event, horizontal: sideways) }
        if event.phase.contains(.mayBegin) || event.phase.contains(.began) && horizontal != nil {
            horizontal = nil
            held = []
        }
        let moved = event.scrollingDeltaX != 0 || event.scrollingDeltaY != 0
        let finished = !event.phase.isDisjoint(with: [.ended, .cancelled]) || !event.momentumPhase.isDisjoint(with: [.ended, .cancelled])
        if horizontal == nil {
            guard moved || finished else {
                if !event.phase.isDisjoint(with: [.mayBegin, .began]) { held.append(event) }
                return
            }
            horizontal = sideways
            for earlier in held { deliver(earlier, horizontal: sideways) }
            held = []
        }
        deliver(event, horizontal: horizontal == true)
        if event.phase.contains(.cancelled) || !event.momentumPhase.isDisjoint(with: [.ended, .cancelled]) { horizontal = nil }
    }

    private var overflows: Bool { (documentView?.frame.width ?? 0) > contentSize.width + 0.5 }

    private func deliver(_ event: NSEvent, horizontal: Bool) {
        if horizontal { super.scrollWheel(with: event) }
        else { nextResponder?.scrollWheel(with: event) }
    }
}

final class CodeTextView: NSTextView {
    private(set) var mirrored = NSRange(location: 0, length: 0)
    private var mirrorsLineEnd = false

    func mirror(_ range: NSRange, throughLineEnd: Bool) {
        guard range != mirrored || throughLineEnd != mirrorsLineEnd else { return }
        mirrored = range
        mirrorsLineEnd = throughLineEnd
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        NSColor.selectedTextBackgroundColor.setFill()
        for rect in mirroredRects() { rect.intersection(dirtyRect).fill() }
        super.draw(dirtyRect)
    }

    private func mirroredRects() -> [NSRect] {
        guard mirrored.length > 0, let layoutManager, let textContainer, NSMaxRange(mirrored) <= (string as NSString).length else { return [] }
        var count = 0
        guard let found = layoutManager.rectArray(forCharacterRange: mirrored, withinSelectedCharacterRange: mirrored, in: textContainer, rectCount: &count) else { return [] }
        var rects = (0..<count).map { found[$0].offsetBy(dx: textContainerOrigin.x, dy: textContainerOrigin.y).intersection(bounds) }
        if mirrorsLineEnd, let last = rects.last { rects[count - 1].size.width = bounds.maxX - last.minX }
        return rects
    }

    override func resignFirstResponder() -> Bool {
        let result = super.resignFirstResponder()
        if result, selectedRange().length > 0 { setSelectedRange(NSRange(location: selectedRange().location, length: 0)) }
        return result
    }
}

final class CodeBlockView: NSView {
    private(set) var info: CodeBlockInfo?
    let label = NSTextField(labelWithString: "")
    let copy = NSButton()
    let scroll = CodeScrollView()
    let text: CodeTextView
    private var contentWidth: CGFloat = 0
    private var hovered = false
    private var copied = 0
    private var target: NSRange?
    private var needsReveal = false

    override var isFlipped: Bool { true }
    override var wantsUpdateLayer: Bool { true }

    override init(frame: NSRect) {
        let storage = NSTextStorage(), layout = NSLayoutManager()
        let container = NSTextContainer(size: NSSize(width: CGFloat.greatestFiniteMagnitude, height: CGFloat.greatestFiniteMagnitude))
        container.widthTracksTextView = false
        container.lineFragmentPadding = 0
        layout.addTextContainer(container)
        storage.addLayoutManager(layout)
        text = CodeTextView(frame: .zero, textContainer: container)
        super.init(frame: frame)
        wantsLayer = true
        layer?.cornerRadius = Radius.r3
        layer?.cornerCurve = .continuous
        layer?.masksToBounds = true
        text.isEditable = false
        text.isSelectable = true
        text.drawsBackground = false
        text.isRichText = false
        text.allowsUndo = false
        text.isAutomaticLinkDetectionEnabled = false
        text.isHorizontallyResizable = false
        text.isVerticallyResizable = false
        scroll.drawsBackground = false
        scroll.borderType = .noBorder
        scroll.hasHorizontalScroller = true
        scroll.hasVerticalScroller = false
        scroll.autohidesScrollers = true
        scroll.scrollerStyle = .overlay
        scroll.verticalScrollElasticity = .none
        scroll.documentView = text
        copy.isBordered = false
        copy.imagePosition = .imageOnly
        copy.target = self
        copy.action = #selector(copyCode)
        copy.toolTip = "Copy code"
        copy.setAccessibilityLabel("Copy code")
        copy.wantsLayer = true
        copy.layer?.cornerRadius = Radius.r2
        copy.alphaValue = 0
        addSubview(scroll)
        addSubview(label)
        addSubview(copy)
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInActiveApp, .inVisibleRect], owner: self))
    }

    required init?(coder: NSCoder) { nil }

    func configure(_ next: CodeBlockInfo) {
        guard info !== next else { return }
        let grows = info.map { next.text.hasPrefix($0.text) } ?? false
        info = next
        copied += 1
        showLanguage([])
        label.isHidden = next.language.isEmpty
        text.textContainerInset = NSSize(width: CodeStyle.side, height: 0)
        text.selectedTextAttributes = [.backgroundColor: P.nsColor("selection")]
        text.textStorage?.setAttributedString(NSAttributedString(string: next.text, attributes: CodeStyle.attributes(color: P.nsColor("text"))))
        if let layout = text.layoutManager, let container = text.textContainer {
            layout.ensureLayout(for: container)
            contentWidth = ceil(layout.usedRect(for: container).width) + 2 * CodeStyle.side
        }
        if !grows {
            scroll.contentView.scroll(to: .zero)
            target = nil
        }
        showCopy(done: false)
        needsDisplay = true
        needsLayout = true
    }

    func highlight(_ hits: [FindMark], language: [FindMark]) {
        showLanguage(language)
        guard let layout = text.layoutManager, let storage = text.textStorage else { return }
        let whole = NSRange(location: 0, length: storage.length)
        layout.removeTemporaryAttribute(.backgroundColor, forCharacterRange: whole)
        layout.removeTemporaryAttribute(.underlineStyle, forCharacterRange: whole)
        let shown = hits.filter { $0.range.location >= 0 && NSMaxRange($0.range) <= storage.length }
        for hit in shown { layout.addTemporaryAttributes(hit.attributes, forCharacterRange: hit.range) }
        let next = shown.first(where: \.active)?.range
        guard next != target else { return }
        target = next
        needsReveal = next != nil
        needsLayout = true
    }

    func mirrorSelection(_ selected: NSRange, block: NSRange) {
        let length = text.textStorage?.length ?? 0
        let start = min(max(0, selected.location - block.location - 1), length)
        let end = min(max(start, NSMaxRange(selected) - block.location - 1), length)
        text.mirror(NSRange(location: start, length: end - start), throughLineEnd: NSMaxRange(selected) > block.location + 1 + length)
    }

    private func showLanguage(_ hits: [FindMark]) {
        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byTruncatingTail
        let value = NSMutableAttributedString(string: info?.language ?? "", attributes: [
            .font: NSFont.systemFont(ofSize: Space.scaled(11), weight: .medium), .foregroundColor: P.nsColor("text3"), .paragraphStyle: style
        ])
        for hit in hits where NSMaxRange(hit.range) <= value.length { value.addAttributes(hit.attributes, range: hit.range) }
        label.attributedStringValue = value
    }

    private func revealTarget() {
        guard needsReveal, let target, bounds.width > 0, let layout = text.layoutManager, let container = text.textContainer else { return }
        needsReveal = false
        let glyphs = layout.glyphRange(forCharacterRange: target, actualCharacterRange: nil)
        let hit = layout.boundingRect(forGlyphRange: glyphs, in: container).offsetBy(dx: text.textContainerOrigin.x, dy: 0)
        let visible = scroll.documentVisibleRect
        guard hit.minX < visible.minX || hit.maxX > visible.maxX else { return }
        let start = hit.minX - max(CodeStyle.side, (visible.width - hit.width) / 2)
        scroll.contentView.scroll(to: NSPoint(x: min(max(0, start), max(0, text.frame.width - visible.width)), y: visible.minY))
        scroll.reflectScrolledClipView(scroll.contentView)
    }

    override func updateLayer() {
        layer?.backgroundColor = P.nsColor("codeBlock").cgColor
        copy.layer?.backgroundColor = P.nsColor("codeBlock").cgColor
        outline(increasedContrast: P.increasesContrast(effectiveAppearance))
    }

    func outline(increasedContrast: Bool) {
        layer?.borderColor = P.nsColor("border").cgColor
        layer?.borderWidth = increasedContrast ? 1 : 0
    }

    override func layout() {
        super.layout()
        let top = CodeStyle.top(info?.language ?? ""), side = CodeStyle.side
        let button = ceil(Space.scaled(22)), inset = ceil(Space.scaled(4))
        copy.frame = NSRect(x: bounds.width - button - inset, y: inset, width: button, height: button)
        let labelHeight = ceil(label.intrinsicContentSize.height)
        label.frame = NSRect(x: side, y: floor((CodeStyle.header - labelHeight) / 2) + 1, width: max(0, copy.frame.minX - side - inset), height: labelHeight)
        scroll.frame = NSRect(x: 0, y: top, width: bounds.width, height: max(0, bounds.height - top))
        text.frame = NSRect(x: 0, y: 0, width: max(contentWidth, bounds.width), height: scroll.frame.height)
        revealTarget()
    }

    override func mouseEntered(with event: NSEvent) { hovered = true; reveal() }
    override func mouseExited(with event: NSEvent) { hovered = false; reveal() }

    private func reveal() {
        NSAnimationContext.runAnimationGroup { context in
            context.duration = 0.12
            copy.animator().alphaValue = hovered ? 1 : 0
        }
    }

    private func showCopy(done: Bool) {
        let image = NSImage(systemSymbolName: done ? "checkmark" : "square.on.square", accessibilityDescription: done ? "Copied" : "Copy code")
        copy.image = image?.withSymbolConfiguration(.init(pointSize: Space.scaled(11), weight: .medium))
        copy.contentTintColor = P.nsColor(done ? "okFg" : "text2")
    }

    @objc private func copyCode() {
        guard let info else { return }
        copyText(info.text)
        copied += 1
        let stamp = copied
        showCopy(done: true)
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.4) { [weak self] in
            guard let self, self.copied == stamp else { return }
            self.showCopy(done: false)
        }
    }
}
