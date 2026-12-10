import XCTest
import AppKit
@testable import Airship

@MainActor final class MessageTextTests: XCTestCase {
    private let source = "Intro line\n\n```swift\nlet value = 1\n```\n\n- item\n\n  ```\n  nested code\n  ```\n\nOutro line"

    private func view() -> MessageTextView {
        let view = MessageTextView.make()
        view.frame = NSRect(x: 0, y: 0, width: 420, height: 400)
        view.show(MessageRender.markdown(MarkdownDocument.parse(source), source: source))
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
        view.show(MessageRender.markdown(MarkdownDocument.parse(plain), source: plain))
        XCTAssertNil(layout.temporaryAttribute(.foregroundColor, atCharacterIndex: 0, effectiveRange: nil))
    }
}
