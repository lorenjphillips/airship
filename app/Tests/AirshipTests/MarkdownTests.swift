import XCTest
@testable import Airship

final class MarkdownTests: XCTestCase {
    private func blocks(_ text: String) -> [MarkdownBlock] {
        MarkdownDocument.parse(text).blocks
    }

    func testEmptyAndWhitespaceOnlyDocuments() {
        for text in ["", " \t", "\n\r\n\t \r \u{2003}"] {
            XCTAssertEqual(MarkdownDocument.parse(text), MarkdownDocument(blocks: []))
        }
    }

    func testParagraphsPreserveRawInlineTextAndTrimLines() {
        XCTAssertEqual(blocks("  **raw**  \n   [label](target)\t\n\nnext `value`"), [
            .paragraph("**raw**\n[label](target)"), .paragraph("next `value`")
        ])
        XCTAssertEqual(blocks("    four\n\ttab\n雪 ☁️ \u{2003}"), [.paragraph(" four\n tab\n雪 ☁️")])
    }

    func testATXHeadingsAndClosingHashes() {
        XCTAssertEqual(blocks("# one #\n## two ###  \n### three###\n#### four\n##### five\n###### six\n#\n## ###"), [
            .heading(level: 1, text: "one"), .heading(level: 2, text: "two"),
            .heading(level: 3, text: "three###"), .heading(level: 4, text: "four"),
            .heading(level: 5, text: "five"), .heading(level: 6, text: "six"),
            .heading(level: 1, text: ""), .heading(level: 2, text: "")
        ])
    }

    func testShebangAndHashWordsAreNotHeadings() {
        XCTAssertEqual(blocks("#!/bin/sh\n#123\n#include\n####### seven"), [
            .paragraph("#!/bin/sh\n#123\n#include\n####### seven")
        ])
    }

    func testBlockIndentationLimit() {
        XCTAssertEqual(blocks("   # heading\n    # text\n\t# tab"), [
            .heading(level: 1, text: "heading"), .paragraph(" # text\n # tab")
        ])
        XCTAssertEqual(blocks("    ```\n    raw"), [.paragraph(" ```\n raw")])
    }

    func testFencePreservesWhitespaceAndSuppressesBlocks() {
        let source = "```swift extra\n# not heading\n- not list\n> not quote\na | b\n- | -\n  value  \n\n```"
        XCTAssertEqual(blocks(source), [
            .code(language: "swift", text: "# not heading\n- not list\n> not quote\na | b\n- | -\n  value  \n")
        ])
    }

    func testIndentedFenceRemovesOnlyOpeningIndentation() {
        XCTAssertEqual(blocks("   ```\n   alpha  \n beta\n\tvalue\n     deep\n   ```"), [
            .code(language: "", text: "alpha  \nbeta\n value\n  deep")
        ])
    }

    func testFenceClosersMatchCharacterAndMinimumLength() {
        XCTAssertEqual(blocks("````lang\n```\n~~~~\n```` suffix\n    ````\n`````  \nafter"), [
            .code(language: "lang", text: "```\n~~~~\n```` suffix\n    ````"), .paragraph("after")
        ])
    }

    func testUnterminatedFenceKeepsBlankLines() {
        XCTAssertEqual(blocks("before\n```\nalpha\n\n beta  \n"), [
            .paragraph("before"), .code(language: "", text: "alpha\n\n beta  \n")
        ])
        XCTAssertEqual(blocks("```"), [.code(language: "", text: "")])
    }

    func testTildeFences() {
        XCTAssertEqual(blocks("~~~text info\n```\n# raw\n~~~~\nend"), [
            .code(language: "text", text: "```\n# raw"), .paragraph("end")
        ])
    }

    func testFencedCodeInsideNumberedListItem() {
        let source = "1. before\n     ```swift extra\n     # not heading\n       body  \n   \n     ```\n   after\n2. next"
        XCTAssertEqual(blocks(source), [.list(ordered: true, start: 1, items: [
            [.paragraph("before"), .code(language: "swift", text: "# not heading\n  body  \n"), .paragraph("after")],
            [.paragraph("next")]
        ])])
    }

    func testFencesEndAtContainerBoundary() {
        XCTAssertEqual(blocks("1. ```\n   # raw\n2. next\noutside"), [
            .list(ordered: true, start: 1, items: [
                [.code(language: "", text: "# raw")], [.paragraph("next\noutside")]
            ])
        ])
        XCTAssertEqual(blocks("> ~~~\n> # raw\noutside"), [
            .quote([.code(language: "", text: "# raw")]), .paragraph("outside")
        ])
    }

    func testIndentedFenceInsideQuote() {
        XCTAssertEqual(blocks(">   ~~~text\n>   # raw\n>\n>   ~~~~\n> tail"), [
            .quote([.code(language: "text", text: "# raw\n"), .paragraph("tail")])
        ])
    }

    func testNestedUnorderedListInsideOrderedList() {
        XCTAssertEqual(blocks("1. parent\n   - child\n     + grandchild\n   - sibling\n2. end"), [
            .list(ordered: true, start: 1, items: [
                [.paragraph("parent"), .list(ordered: false, start: 1, items: [
                    [.paragraph("child"), .list(ordered: false, start: 1, items: [[.paragraph("grandchild")]])],
                    [.paragraph("sibling")]
                ])],
                [.paragraph("end")]
            ])
        ])
    }

    func testOrderedStartNumbersAndMarkerWidths() {
        XCTAssertEqual(blocks("12. first\n    continued\n13. second"), [
            .list(ordered: true, start: 12, items: [[.paragraph("first\ncontinued")], [.paragraph("second")]])
        ])
        XCTAssertEqual(blocks("0) zero\n1) one"), [
            .list(ordered: true, start: 0, items: [[.paragraph("zero")], [.paragraph("one")]])
        ])
        XCTAssertEqual(blocks("123456789. maximum"), [
            .list(ordered: true, start: 123456789, items: [[.paragraph("maximum")]])
        ])
        XCTAssertEqual(blocks("1234567890. too many\n-no space\n2.no space"), [
            .paragraph("1234567890. too many\n-no space\n2.no space")
        ])
    }

    func testTabsCountAsFourIndentationColumns() {
        XCTAssertEqual(blocks("12. first\n\tcontinued\n\n\tsecond paragraph\n13. next"), [
            .list(ordered: true, start: 12, items: [
                [.paragraph("first\ncontinued"), .paragraph("second paragraph")], [.paragraph("next")]
            ])
        ])
    }

    func testListParagraphsLazyContinuationAndBlankSeparatedItems() {
        XCTAssertEqual(blocks("- first\nlazy\n\n  second paragraph\n\n- third\n\n"), [
            .list(ordered: false, start: 1, items: [
                [.paragraph("first\nlazy"), .paragraph("second paragraph")], [.paragraph("third")]
            ])
        ])
        XCTAssertEqual(blocks("- # heading\noutside"), [
            .list(ordered: false, start: 1, items: [[.heading(level: 1, text: "heading")]]), .paragraph("outside")
        ])
    }

    func testListMarkerChangesStartNewLists() {
        XCTAssertEqual(blocks("- dash\n* star\n+ plus\n2. numbered\n3. again\n- final"), [
            .list(ordered: false, start: 1, items: [[.paragraph("dash")]]),
            .list(ordered: false, start: 1, items: [[.paragraph("star")]]),
            .list(ordered: false, start: 1, items: [[.paragraph("plus")]]),
            .list(ordered: true, start: 2, items: [[.paragraph("numbered")], [.paragraph("again")]]),
            .list(ordered: false, start: 1, items: [[.paragraph("final")]])
        ])
    }

    func testTaskListTextStaysRaw() {
        XCTAssertEqual(blocks("- [ ] pending\n- [x] done"), [
            .list(ordered: false, start: 1, items: [[.paragraph("[ ] pending")], [.paragraph("[x] done")]])
        ])
    }

    func testEmptyItemsAndQuotes() {
        XCTAssertEqual(blocks("- \n- \n\n>\n>"), [
            .list(ordered: false, start: 1, items: [[], []]), .quote([])
        ])
    }

    func testOrderedListsOnlyInterruptParagraphAtOne() {
        XCTAssertEqual(blocks("intro\n2. raw\n0) raw too\n1) item"), [
            .paragraph("intro\n2. raw\n0) raw too"),
            .list(ordered: true, start: 1, items: [[.paragraph("item")]])
        ])
        XCTAssertEqual(blocks("intro\n\n8. item"), [
            .paragraph("intro"), .list(ordered: true, start: 8, items: [[.paragraph("item")]])
        ])
    }

    func testQuoteContainingListAndMultipleBlocks() {
        XCTAssertEqual(blocks("> - one\n>   - nested\n> - two\n>\n> tail"), [
            .quote([
                .list(ordered: false, start: 1, items: [
                    [.paragraph("one"), .list(ordered: false, start: 1, items: [[.paragraph("nested")]])],
                    [.paragraph("two")]
                ]), .paragraph("tail")
            ])
        ])
    }

    func testQuoteLazyContinuationAndBoundaries() {
        XCTAssertEqual(blocks("  > first\nlazy\n>again\n\noutside\n> # heading\nnext"), [
            .quote([.paragraph("first\nlazy\nagain")]), .paragraph("outside"),
            .quote([.heading(level: 1, text: "heading")]), .paragraph("next")
        ])
        XCTAssertEqual(blocks("> first\n2. lazy\n1. outside"), [
            .quote([.paragraph("first\n2. lazy")]),
            .list(ordered: true, start: 1, items: [[.paragraph("outside")]])
        ])
    }

    func testTableAlignmentsEscapesCodeSpansAndRowWidths() {
        let source = #"""
        | Left | Middle | Right | Default |
        | :--- | :---: | ---: | --- |
        | a\|b | `x|y` | c | d |
        | short |
        | one | two | three | four | ignored |
        """#
        XCTAssertEqual(blocks(source), [.table(
            header: ["Left", "Middle", "Right", "Default"],
            alignments: [.leading, .center, .trailing, .leading],
            rows: [["a|b", "`x|y`", "c", "d"], ["short", "", "", ""], ["one", "two", "three", "four"]]
        )])
    }

    func testSparseTableLimitIncludesHeaderAndPadding() {
        let header = String(repeating: "A|", count: 16) + "\n" + String(repeating: "---|", count: 16)
        let atLimit = header + String(repeating: "\n|x", count: 31)
        guard case .table(let titles, _, let rows) = blocks(atLimit).first else {
            return XCTFail("The last row within the budget should still render as a table")
        }
        XCTAssertEqual(titles.count + rows.reduce(0) { $0 + $1.count }, 512)
        let over = atLimit + "\n| **raw** \\| `a|b`  "
        XCTAssertEqual(blocks("intro\n" + over + "\nafter"), [.paragraph("intro"), .source(over), .paragraph("after")])
        let wide = String(repeating: "x|", count: 513) + "\n" + String(repeating: "-|", count: 513)
        let tall = "|x|\n|-|" + String(repeating: "\n|y", count: 512)
        for source in [wide, tall, header + String(repeating: "\n|", count: 5000)] {
            XCTAssertEqual(blocks(source), [.source(source)])
        }
        let quoted = "> " + over.replacingOccurrences(of: "\n", with: "\n> ")
        XCTAssertEqual(blocks(quoted), [.quote([.source(over)])])
    }

    func testTableDirectlyAfterParagraph() {
        XCTAssertEqual(blocks("intro\nA | B\n- | -\nx | y\nafter"), [
            .paragraph("intro"), .table(header: ["A", "B"], alignments: [.leading, .leading], rows: [["x", "y"]]),
            .paragraph("after")
        ])
    }

    func testTablesWithOptionalOuterPipesAndNoBody() {
        XCTAssertEqual(blocks(" A | B \n :- | -: \n\n| Only |\n| :--: |"), [
            .table(header: ["A", "B"], alignments: [.leading, .trailing], rows: []),
            .table(header: ["Only"], alignments: [.center], rows: [])
        ])
        XCTAssertEqual(blocks("| |\n|-|"), [.table(header: [""], alignments: [.leading], rows: [])])
    }

    func testTableDelimitersMustMatchHeaderAndContainDashes() {
        for text in ["A | B\n--- | --- | ---", "A | B\n: | ---", "A | B\n-- x | ---", "A | B\n-- -- | ---"] {
            XCTAssertEqual(blocks(text), [.paragraph(text)])
        }
    }

    func testTableCodeSpanRunsAndUnmatchedBackticks() {
        let source = #"""
        A | B | C
        - | - | -
        ``a`|b`` | c | d
        `open | value | last
        a\\|b|c
        """#
        XCTAssertEqual(blocks(source), [.table(header: ["A", "B", "C"], alignments: [.leading, .leading, .leading], rows: [
            ["``a`|b``", "c", "d"], ["`open", "value", "last"], [#"a\\"#, "b", "c"]
        ])])
    }

    func testTableEscapedBackticksAndUnmatchedRuns() {
        let source = #"""
        A | B
        - | -
        \``a|b` | c
        ``a|b` | c
        """#
        XCTAssertEqual(blocks(source), [.table(header: ["A", "B"], alignments: [.leading, .leading], rows: [
            [#"\``a|b`"#, "c"], ["``a", "b`"]
        ])])
    }

    func testTablesInsideContainersAndBodyTermination() {
        XCTAssertEqual(blocks("> A | B\n> - | -\n> x | y\n>\n> tail"), [
            .quote([.table(header: ["A", "B"], alignments: [.leading, .leading], rows: [["x", "y"]]), .paragraph("tail")])
        ])
        XCTAssertEqual(blocks("- A | B\n  - | -\n  x | y\n\noutside"), [
            .list(ordered: false, start: 1, items: [[
                .table(header: ["A", "B"], alignments: [.leading, .leading], rows: [["x", "y"]])
            ]]), .paragraph("outside")
        ])
    }

    func testRulesVersusListsAndUnsupportedSetextHeadings() {
        XCTAssertEqual(blocks("---\n- a\n\n* * *\n___\ntext\n---\n--\n- _ -"), [
            .rule, .list(ordered: false, start: 1, items: [[.paragraph("a")]]),
            .rule, .rule, .paragraph("text"), .rule, .paragraph("--"),
            .list(ordered: false, start: 1, items: [[.paragraph("_ -")]])
        ])
    }

    func testEveryBlockStartInterruptsParagraph() {
        XCTAssertEqual(blocks("a\n# h\nb\n```\nc\n```\nd\n- e\nf\n> g\nh\n___"), [
            .paragraph("a"), .heading(level: 1, text: "h"), .paragraph("b"), .code(language: "", text: "c"),
            .paragraph("d"), .list(ordered: false, start: 1, items: [[.paragraph("e\nf")]]),
            .quote([.paragraph("g\nh")]), .rule
        ])
    }

    func testCRLFAndCarriageReturnNormalization() {
        XCTAssertEqual(blocks("  one \r\n two\t\r# head\r\n\r\n- item\r\n"), [
            .paragraph("one\ntwo"), .heading(level: 1, text: "head"),
            .list(ordered: false, start: 1, items: [[.paragraph("item")]])
        ])
        XCTAssertEqual(blocks("```\r\na\rb\r\n```"), [.code(language: "", text: "a\nb")])
    }

    func testDepthCapPreservesDeeperContentAsParagraph() {
        var nested = blocks(String(repeating: "> ", count: 200) + "end")
        for _ in 0..<16 {
            guard case .quote(let children) = nested.first else {
                XCTFail("Expected quote within nesting limit")
                return
            }
            XCTAssertEqual(nested.count, 1)
            nested = children
        }
        XCTAssertEqual(nested, [.paragraph(String(repeating: "> ", count: 184) + "end")])
    }

    func testPathologicalTwoHundredKilobyteInputsComplete() {
        let nested = String(repeating: "- ", count: 100_000) + "end"
        XCTAssertFalse(blocks(nested).isEmpty)
        let pipes = String(repeating: "`|", count: 100_000) + "\n-"
        XCTAssertEqual(blocks(pipes), [.paragraph(pipes)])
    }

    func testMegabyteParagraphCompletes() {
        let text = String(repeating: "raw ", count: 262_144)
        XCTAssertEqual(blocks(text), [.paragraph(String(text.dropLast()))])
    }
}
