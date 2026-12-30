import XCTest
import AppKit
@testable import Airship

@MainActor final class MessageTextTests: XCTestCase {
    private let source = "Intro line\n\n```swift\nlet value = 1\n```\n\n- item\n\n  ```\n  nested code\n  ```\n\nOutro line"

    private func view() -> MessageTextView {
        let view = MessageTextView.make()
        view.frame = NSRect(x: 0, y: 0, width: 420, height: 400)
        view.show(MessageRender.markdown(MarkdownDocument.parse(source)))
        return view
    }

    private func alpha(_ text: NSAttributedString, at needle: String) throws -> CGFloat {
        let range = (text.string as NSString).range(of: needle)
        XCTAssertNotEqual(range.location, NSNotFound, needle)
        let color = try XCTUnwrap(text.attribute(.foregroundColor, at: range.location, effectiveRange: nil) as? NSColor, needle)
        return try XCTUnwrap(color.usingColorSpace(.sRGB), needle).alphaComponent
    }

    func testCopiedFenceKeepsItsInkInRichText() throws {
        let view = view()
        view.selectAll(nil)
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        XCTAssertTrue(view.writeSelection(to: board, types: view.writablePasteboardTypes))
        XCTAssertTrue(board.string(forType: .string)?.contains("let value = 1") == true)
        let data = try XCTUnwrap(board.data(forType: .rtf))
        let pasted = try NSAttributedString(data: data, options: [.documentType: NSAttributedString.DocumentType.rtf], documentAttributes: nil)
        for needle in ["Intro line", "let value = 1", "nested code", "Outro line"] {
            XCTAssertEqual(try alpha(pasted, at: needle), 1, accuracy: 0.01, needle)
        }
        pasted.enumerateAttribute(.foregroundColor, in: NSRange(location: 0, length: pasted.length)) { value, range, _ in
            let alpha = (value as? NSColor)?.usingColorSpace(.sRGB)?.alphaComponent ?? 1
            XCTAssertGreaterThan(alpha, 0, (pasted.string as NSString).substring(with: range))
        }
    }

    func testOversizedTablesCopyAsLiteralSource() {
        let wide = String(repeating: "**a**|", count: 513) + "\n" + String(repeating: "---|", count: 513)
        let tall = "| x |\n| --- |" + String(repeating: "\n| `a|b` \\| 雪  ", count: 512)
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        for source in [wide, tall] {
            let view = MessageTextView.make()
            view.show(rendered(source))
            view.selectAll(nil)
            board.clearContents()
            XCTAssertTrue(view.writeSelection(to: board, types: [.string]))
            XCTAssertEqual(board.string(forType: .string), source)
        }
    }

    func testFenceTextIsHiddenOnlyOnScreen() throws {
        let view = view()
        let storage = try XCTUnwrap(view.textStorage), layout = try XCTUnwrap(view.layoutManager)
        let text = storage.string as NSString
        for needle in ["let value = 1", "nested code"] {
            let range = text.range(of: needle)
            XCTAssertNotEqual(range.location, NSNotFound, needle)
            XCTAssertEqual(try alpha(storage, at: needle), 1, accuracy: 0.01, needle)
            for index in [range.location - 1, range.location, NSMaxRange(range)] {
                XCTAssertEqual(layout.temporaryAttribute(.foregroundColor, atCharacterIndex: index, effectiveRange: nil) as? NSColor, .clear, needle)
            }
        }
        for needle in ["Intro line", "item", "Outro line"] {
            XCTAssertNil(layout.temporaryAttribute(.foregroundColor, atCharacterIndex: text.range(of: needle).location, effectiveRange: nil), needle)
        }
        let plain = "Plain reply"
        view.show(MessageRender.markdown(MarkdownDocument.parse(plain)))
        XCTAssertNil(layout.temporaryAttribute(.foregroundColor, atCharacterIndex: 0, effectiveRange: nil))
    }

    private func rendered(_ source: String) -> NSAttributedString {
        MessageRender.markdown(MarkdownDocument.parse(source))
    }

    private func shown(_ source: String, width: CGFloat = 420) -> MessageTextView {
        let view = MessageTextView.make()
        view.show(rendered(source))
        view.frame = NSRect(x: 0, y: 0, width: width, height: view.height(for: width))
        view.layoutSubtreeIfNeeded()
        return view
    }

    private func codeRuns(_ text: NSAttributedString) -> [(text: String, info: CodeBlockInfo)] {
        var runs: [(String, CodeBlockInfo)] = []
        text.enumerateAttribute(.airshipCode, in: NSRange(location: 0, length: text.length)) { value, range, _ in
            if let info = value as? CodeBlockInfo { runs.append(((text.string as NSString).substring(with: range), info)) }
        }
        return runs
    }

    func testCodeRunIsHeaderThenTextThenTerminator() {
        let runs = codeRuns(rendered("Intro\n\n```swift\nlet a = 1\n\nlet b = 2\n```\n\nOutro"))
        XCTAssertEqual(runs.map(\.text), ["\nlet a = 1\n\nlet b = 2\n"])
        XCTAssertEqual(runs.first?.info.text, "let a = 1\n\nlet b = 2")
        XCTAssertEqual(runs.first?.info.language, "swift")
    }

    func testTrailingNewlinesAreTrimmedButEmptyFencesStay() {
        XCTAssertEqual(rendered("Intro\n\n").string, "Intro")
        XCTAssertEqual(codeRuns(rendered("```\nalpha\n```")).map(\.text), ["\nalpha"])
        XCTAssertEqual(codeRuns(rendered("```\nalpha\n\n")).map(\.text), ["\nalpha"])
        for source in ["Intro\n\n```swift\n", "Intro\n\n```\n```", "```sh", "```\nalpha\n```\n\n```\n```"] {
            XCTAssertEqual(codeRuns(rendered(source)).last?.text, "\n\n", source)
        }
    }

    func testTrailingEmptyFenceFillsTheMessageHeight() throws {
        let view = shown("Intro\n\n```swift\n")
        let block = try XCTUnwrap(view.codeViews.first)
        XCTAssertEqual(block.frame.height, CodeStyle.top("swift") + CodeStyle.edge + CodeStyle.line, accuracy: 1)
        XCTAssertEqual(block.frame.maxY, view.frame.height, accuracy: 1)
    }

    func testInlineCodeChipStopsBeforeTheParagraphEnd() {
        let text = rendered("Run `make`\n\nNext")
        let code = (text.string as NSString).range(of: "make")
        XCTAssertNotNil(text.attribute(.airshipChip, at: NSMaxRange(code) - 1, effectiveRange: nil))
        XCTAssertNil(text.attribute(.airshipChip, at: NSMaxRange(code), effectiveRange: nil))
    }

    private final class StorageEdits: NSObject {
        var count = 0
        @objc func record(_ note: Notification) { count += 1 }
    }

    func testSteppingFindLeavesMarkdownStorageIntactUntilDocumentOrStyleChanges() throws {
        let item = ChatItem(TranscriptEvent(id: "reply", kind: "assistant", text: source))
        let view = MessageTextView.make()
        let style = MarkdownStyle()
        view.show(.markdown(item.markdown, style))
        let storage = try XCTUnwrap(view.textStorage), layout = try XCTUnwrap(view.layoutManager)
        let height = view.height(for: 420)
        let edits = StorageEdits()
        NotificationCenter.default.addObserver(edits, selector: #selector(StorageEdits.record(_:)), name: NSTextStorage.didProcessEditingNotification, object: storage)
        defer { NotificationCenter.default.removeObserver(edits) }
        let lines = FindText.ranges(view.string, "line")
        XCTAssertEqual(lines.count, 2)
        for ordinal in [0, 1, 0] {
            view.show(.markdown(item.markdown, style))
            view.highlight("line", active: ordinal)
            for (index, line) in lines.enumerated() {
                let underline = layout.temporaryAttribute(.underlineStyle, atCharacterIndex: line.location, effectiveRange: nil) as? Int
                XCTAssertEqual(underline, (index == ordinal ? NSUnderlineStyle.double : .single).rawValue)
                XCTAssertNil(storage.attribute(.underlineStyle, at: line.location, effectiveRange: nil))
            }
            XCTAssertEqual(view.height(for: 420), height)
        }
        XCTAssertEqual(edits.count, 0)
        view.show(.markdown(item.markdown, MarkdownStyle(tone: "text2")))
        XCTAssertGreaterThan(edits.count, 0)
        let prior = edits.count
        item.update(TranscriptEvent(id: item.id, kind: "assistant", text: "Updated **reply**"))
        view.show(.markdown(item.markdown, MarkdownStyle(tone: "text2")))
        XCTAssertGreaterThan(edits.count, prior)
        XCTAssertEqual(view.string, "Updated reply")
        XCTAssertTrue(view.codeViews.isEmpty)
    }

    func testFindCountsFenceLanguageLikeTheSource() throws {
        let source = "json\n\n```json\n{ json }\n```\n\njson"
        let view = shown(source)
        let block = try XCTUnwrap(view.codeViews.first)
        let storage = try XCTUnwrap(view.textStorage), outer = try XCTUnwrap(view.layoutManager), inner = try XCTUnwrap(block.text.layoutManager)
        let hits = FindText.ranges(storage.string, "json")
        XCTAssertEqual(FindText.ranges(source, "json").count, hits.count + 1)
        func active(_ value: Any?) -> Bool { value as? Int == NSUnderlineStyle.double.rawValue }
        for ordinal in 0..<4 {
            view.highlight("json", active: ordinal)
            let marks = [
                active(outer.temporaryAttribute(.underlineStyle, atCharacterIndex: hits[0].location, effectiveRange: nil)),
                active(block.label.attributedStringValue.attribute(.underlineStyle, at: 0, effectiveRange: nil)),
                active(inner.temporaryAttribute(.underlineStyle, atCharacterIndex: 2, effectiveRange: nil)),
                active(outer.temporaryAttribute(.underlineStyle, atCharacterIndex: hits[2].location, effectiveRange: nil))
            ]
            XCTAssertEqual(marks, (0..<4).map { $0 == ordinal }, "hit \(ordinal)")
        }
        view.highlight("", active: nil)
        XCTAssertNil(block.label.attributedStringValue.attribute(.underlineStyle, at: 0, effectiveRange: nil))
        XCTAssertNil(inner.temporaryAttribute(.underlineStyle, atCharacterIndex: 2, effectiveRange: nil))
    }

    func testActiveMatchScrollsIntoViewSideways() throws {
        let line = "start " + String(repeating: "x", count: 300) + " needle " + String(repeating: "y", count: 100)
        let view = shown("```\n\(line)\n```\n\nstart needle")
        let block = try XCTUnwrap(view.codeViews.first)
        let layout = try XCTUnwrap(block.text.layoutManager), container = try XCTUnwrap(block.text.textContainer)
        let hit = layout.boundingRect(forGlyphRange: (line as NSString).range(of: "needle"), in: container).offsetBy(dx: CodeStyle.side, dy: 0)
        XCTAssertGreaterThan(hit.minX, block.scroll.documentVisibleRect.maxX)
        view.highlight("needle", active: 1)
        view.layoutSubtreeIfNeeded()
        XCTAssertEqual(block.scroll.documentVisibleRect.minX, 0)
        view.highlight("needle", active: 0)
        view.layoutSubtreeIfNeeded()
        XCTAssertLessThanOrEqual(block.scroll.documentVisibleRect.minX, hit.minX)
        XCTAssertGreaterThanOrEqual(block.scroll.documentVisibleRect.maxX, hit.maxX)
        block.scroll.contentView.scroll(to: .zero)
        view.show(rendered("```\n\(line) more\n```\n\nstart needle"))
        view.highlight("needle", active: 0)
        view.layoutSubtreeIfNeeded()
        XCTAssertEqual(block.scroll.documentVisibleRect.minX, 0)
        view.highlight("start", active: 0)
        view.highlight("needle", active: 0)
        view.layoutSubtreeIfNeeded()
        XCTAssertGreaterThan(block.scroll.documentVisibleRect.minX, 0)
    }

    private func pixels(_ view: NSView) throws -> [NSColor] {
        let image = try XCTUnwrap(view.bitmapImageRepForCachingDisplay(in: view.bounds))
        view.cacheDisplay(in: view.bounds, to: image)
        return (0..<image.pixelsHigh).compactMap { image.colorAt(x: image.pixelsWide - 4, y: $0) }
    }

    func testOuterSelectionShowsThroughCodeBlocks() throws {
        let view = shown("Intro\n\n```swift\nfirst\nsecond\n```\n\nOutro")
        let text = try XCTUnwrap(view.codeViews.first).text
        let clear = try pixels(text)
        view.selectAll(nil)
        XCTAssertEqual(text.mirrored, NSRange(location: 0, length: 12))
        let selected = try pixels(text)
        XCTAssertEqual(clear.count, selected.count)
        let changed = zip(clear, selected).filter { $0 != $1 }.count
        XCTAssertGreaterThan(changed, clear.count * 3 / 4)
        let second = (view.string as NSString).range(of: "second")
        view.setSelectedRange(NSRange(location: second.location, length: view.string.utf16.count - second.location))
        XCTAssertEqual(text.mirrored, NSRange(location: 6, length: 6))
        view.setSelectedRange(NSRange(location: 0, length: 3))
        XCTAssertEqual(text.mirrored.length, 0)
        XCTAssertEqual(try pixels(text), clear)
    }

    func testCopyButtonsAreAccessibleChildren() {
        let view = shown("```\none\n```\n\n```\ntwo\n```")
        let labels = (view.accessibilityChildren() ?? []).compactMap { ($0 as? NSAccessibilityProtocol)?.accessibilityLabel() }
        XCTAssertEqual(labels, ["Copy code", "Copy code"])
        view.show(rendered("Plain"))
        XCTAssertEqual(view.accessibilityChildren()?.count ?? 0, 0)
    }

    func testCodeBlockGainsABorderInHighContrast() {
        let block = CodeBlockView(frame: NSRect(x: 0, y: 0, width: 200, height: 60))
        block.outline(increasedContrast: true)
        XCTAssertEqual(block.layer?.borderWidth, 1)
        block.outline(increasedContrast: false)
        XCTAssertEqual(block.layer?.borderWidth, 0)
        block.updateLayer()
        XCTAssertEqual(block.layer?.borderWidth, P.increasesContrast(block.effectiveAppearance) ? 1 : 0)
    }

    private final class WheelProbe: NSResponder {
        var received: [NSEvent] = []
        override func scrollWheel(with event: NSEvent) { received.append(event) }
    }

    private func wheel(_ dx: Int32, _ dy: Int32, phase: Int64 = 0, momentum: Int64 = 0) throws -> NSEvent {
        let event = try XCTUnwrap(CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2, wheel1: dy, wheel2: dx, wheel3: 0))
        event.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
        event.setIntegerValueField(.scrollWheelEventScrollPhase, value: phase)
        event.setIntegerValueField(.scrollWheelEventMomentumPhase, value: momentum)
        return try XCTUnwrap(NSEvent(cgEvent: event))
    }

    func testScrollGestureKeepsItsFirstDirection() throws {
        let view = shown("```\n" + String(repeating: "x", count: 400) + "\n```")
        let scroll = try XCTUnwrap(view.codeViews.first).scroll
        let owner = scroll.nextResponder, probe = WheelProbe()
        scroll.nextResponder = probe
        defer { scroll.nextResponder = owner }
        func forwarded(_ events: [NSEvent]) -> Int {
            probe.received = []
            for event in events { scroll.scrollWheel(with: event) }
            return probe.received.count
        }
        let began: Int64 = 1, changed: Int64 = 2, ended: Int64 = 4, resting: Int64 = 128
        XCTAssertEqual(forwarded([
            try wheel(0, 0, phase: resting), try wheel(0, 0, phase: began), try wheel(-9, 1, phase: changed), try wheel(-1, 6, phase: changed),
            try wheel(0, 0, phase: ended), try wheel(-3, 0, momentum: 1), try wheel(0, 0, momentum: 3)
        ]), 0)
        let vertical = [
            try wheel(0, 0, phase: began), try wheel(1, 9, phase: changed), try wheel(8, 1, phase: changed),
            try wheel(0, 0, phase: ended), try wheel(2, 1, momentum: 1), try wheel(0, 0, momentum: 3)
        ]
        XCTAssertEqual(forwarded(vertical), vertical.count)
        XCTAssertEqual(probe.received.first?.phase, .began)
        XCTAssertEqual(forwarded([try wheel(-9, 0, phase: began), try wheel(0, 0, phase: ended)]), 0)
        XCTAssertEqual(forwarded([try wheel(0, 5), try wheel(5, 0)]), 1)
    }
}
