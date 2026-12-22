import Foundation
@testable import AirshipMobileCore

struct ChatTests {
    private func agent(_ text: String, id: String = "answer") -> ChatTurn {
        ChatTurn(TranscriptEvent(id: id, kind: "assistant", text: text))
    }

    func testTurns() throws {
        let source = "  **hello**\t👩🏾‍💻 e\u{301}\r\n"
        var event = TranscriptEvent(id: "turn", kind: "user", text: source, truncated: true)
        let human = ChatTurn(event)
        try expectEqual(human.kind, .human)
        try expectEqual(human.blocks.map(\.content), [.literal(source)])
        try expectTrue(human.isTruncated)
        try expectEqual(Array(human.copyText.utf8), Array(source.utf8))
        event.kind = "thinking"
        event.truncated = false
        let thinking = ChatTurn(event)
        try expectEqual(thinking.kind, .thinking)
        try expectFalse(thinking.isTruncated)
        guard case .paragraph(let body) = thinking.blocks.first?.content else { throw CheckFailure("Expected thinking") }
        try expectEqual(String(body.characters), "  hello\t👩🏾‍💻 e\u{301}")
        event.kind = "notice"
        try expectEqual(ChatTurn(event).kind, .notice)
        event.kind = "future"
        try expectEqual(ChatTurn(event).kind, .unknown("future"))
        try expectEqual(ChatTurn(event).blocks.map(\.content), [.literal(source)])
        let empty = ChatTurn(TranscriptEvent(id: "empty"))
        try expectEqual(empty.kind, .unknown(nil))
        try expectEqual(empty.blocks.first?.content, .literal("Unknown event"))
        try expectEqual(empty.copyText, "")
        let notice = ChatTurn(TranscriptEvent(id: "update", kind: "notice"))
        try expectEqual(notice.blocks.first?.content, .literal("Session updated"))
    }

    func testMarkdown() throws {
        let source = """
        ## Café 👋
        One *two* **three** `four`\u{20}
          five

        3. alpha
           - child
             1) nested
           + sibling
        4. beta
        > > quote

        | Name | Value | Units |
        | :--- | ---: | :---: |
        | A\\|B | 42 | µs |
        """
        let turn = agent(source)
        try expectEqual(turn.kind, .agent)
        try expectEqual(turn.copyText, source)
        let blocks = turn.blocks.map(\.content)
        try expectEqual(blocks.count, 9)
        try expectEqual(blocks[0], .heading(level: 2, text: "Café 👋"))
        guard case .paragraph(let body) = blocks[1] else { throw CheckFailure("Expected paragraph") }
        try expectEqual(String(body.characters), "One two three four \n  five")
        try expectEqual(body.runs.compactMap(\.inlinePresentationIntent), [.emphasized, .stronglyEmphasized, .code])
        try expectEqual(Array(blocks.dropFirst(2)), [
            .listItem(depth: 0, marker: "3.", text: "alpha"),
            .listItem(depth: 1, marker: "-", text: "child"),
            .listItem(depth: 2, marker: "1)", text: "nested"),
            .listItem(depth: 1, marker: "+", text: "sibling"),
            .listItem(depth: 0, marker: "4.", text: "beta"),
            .quote(depth: 2, text: "quote"),
            .table(header: ["Name", "Value", "Units"], alignment: [.leading, .trailing, .center], rows: [["A|B", "42", "µs"]]),
        ])
    }

    func testSoftBreaks() throws {
        let source = "**bold\nstill bold** end\n\nsee [the\nguide](https://a.example/) now"
        let turn = agent(source)
        try expectEqual(turn.copyText, source)
        try expectEqual(turn.blocks.count, 2)
        guard case .paragraph(let bold) = turn.blocks[0].content,
              case .paragraph(let link) = turn.blocks[1].content else { throw CheckFailure("Expected paragraphs") }
        try expectEqual(String(bold.characters), "bold\nstill bold end")
        try expectEqual(String(link.characters), "see the\nguide now")
        for word in ["bold", "still bold"] {
            let range = try require(bold.range(of: word))
            try expectEqual(bold[range].inlinePresentationIntent, .stronglyEmphasized)
        }
        for word in ["the", "guide"] {
            let range = try require(link.range(of: word))
            try expectEqual(link[range].link?.absoluteString, "https://a.example/")
        }
    }

    func testLinksAndMalformedInput() throws {
        let links = """
        [guide](https://docs.example/page?q=a#top) [file](file:///example) [script](javascript:alert%281%29)
        [login](https://user@docs.example/) [local](/path) [plain](http://docs.example/)
        ![alt](https://images.example/pic) [scheme](custom://open)
        """
        guard case .paragraph(let body) = agent(links).blocks.first?.content else { throw CheckFailure("Expected links") }
        try expectEqual(body.runs.compactMap { $0.link?.absoluteString }, ["https://docs.example/page?q=a#top"])
        try expectTrue(body.runs.allSatisfy { $0.imageURL == nil })
        try expectEqual(String(body.characters), "guide file script\nlogin local plain\nalt scheme")
        let broken = "####### title\r\n**open [broken](\r\n| a | b |\r\n| --- | oops |"
        try expectEqual(agent(broken).blocks.map(\.content), [.paragraph(AttributedString(broken))])
    }

    func testStreamingCode() throws {
        let prefix = "## Example\r\n\r\n````swift title\r\n"
        let payload = "\tlet x = \"```\"  \r\n```\r\n\r\n  e\u{301} 🪐\r\n"
        let partial = agent(prefix + payload)
        let complete = agent(prefix + payload + "`````  \r\nEnd")
        try expectEqual(partial.blocks.map(\.id), Array(complete.blocks.prefix(2).map(\.id)))
        try expectEqual(complete.blocks.map(\.id.line), [0, 2, 8])
        try expectTrue(complete.blocks.first?.id != agent(prefix, id: "other").blocks.first?.id)
        guard case .code(let open) = partial.blocks.last?.content,
              case .code(let closed) = complete.blocks[1].content else { throw CheckFailure("Expected fences") }
        try expectFalse(open.isClosed)
        try expectTrue(closed.isClosed)
        try expectEqual(closed.language, "swift")
        try expectEqual(Array(open.copyText.utf8), Array(payload.utf8))
        try expectEqual(Array(closed.copyText.utf8), Array(payload.utf8))
        try expectNil(closed.diffLines)
        let growing = agent("~~~\n  a\tb")
        try expectEqual(growing.blocks.first?.content, .code(ChatCode("  a\tb", language: nil, isClosed: false)))
        let indented = agent("```\n    ```\n``` trailing\n```")
        try expectEqual(indented.blocks.map(\.content), [.code(ChatCode("    ```\n``` trailing\n", language: nil))])
    }

    func testIndentedCode() throws {
        let nested = "- a\n  - b\n    ```c\n    int *p = __x__;\n    ```"
        try expectEqual(agent(nested).blocks.map(\.content), [
            .listItem(depth: 0, marker: "-", text: "a"),
            .listItem(depth: 1, marker: "-", text: "b"),
            .code(ChatCode("    int *p = __x__;\n", language: "c")),
        ])
        let literal = "    let x = *y*"
        try expectEqual(agent(literal).blocks.map(\.content), [.code(ChatCode(literal, language: nil))])
        try expectEqual(agent("Example\n\n" + literal).blocks.map(\.content), [
            .paragraph("Example"), .code(ChatCode(literal, language: nil)),
        ])
        let body = "        let x = *y*  \r\n\r\n        # __z__\r\n"
        let turn = agent("- a\n  - b\n\n" + body + "\n  - c")
        try expectEqual(turn.blocks.count, 4)
        guard case .code(let code) = turn.blocks[2].content else { throw CheckFailure("Expected indented code") }
        try expectEqual(Array(code.copyText.utf8), Array(body.utf8))
        try expectEqual(turn.blocks.last?.content, .listItem(depth: 1, marker: "-", text: "c"))
    }

    func testListContinuation() throws {
        let turn = agent("1. Install\n   - sub a\n   ```sh\n   echo hi\n   ```\n   - sub b\n2. Next")
        try expectEqual(turn.blocks.map(\.content), [
            .listItem(depth: 0, marker: "1.", text: "Install"),
            .listItem(depth: 1, marker: "-", text: "sub a"),
            .code(ChatCode("   echo hi\n", language: "sh")),
            .listItem(depth: 1, marker: "-", text: "sub b"),
            .listItem(depth: 0, marker: "2.", text: "Next"),
        ])
        let continued = agent("1. Install\n   details\n   - child")
        try expectEqual(continued.blocks.last?.content, .listItem(depth: 1, marker: "-", text: "child"))
    }

    func testDiffBoundary() throws {
        let patch = "--- a/a\n+++ b/a\n@@ -1,2 +1,2 @@ section\n\n+ b\n-c\n"
        let more = "@@ -5 +5,0 @@\n- removed\n@@ -9,0 +9 @@\n+ added\n\\ No newline at end of file\n"
        for text in [patch, patch + more] {
            try expectEqual(agent(text + "- item").blocks.map(\.content), [
                .code(ChatCode(text, language: "diff")),
                .listItem(depth: 0, marker: "-", text: "item"),
            ])
        }
    }

    func testDiff() throws {
        let patch = "diff --git a/a b/a\r\n--- a/a\r\n+++ b/a\r\n@@ -1,2 +1,2 @@\r\n keep\r\n-old\r\n+new  \r\n"
        for turn in [agent(patch + "Done"), agent("~~~patch\r\n" + patch + "~~~")] {
            guard case .code(let code) = turn.blocks.first?.content else { throw CheckFailure("Expected diff") }
            try expectEqual(Array(code.copyText.utf8), Array(patch.utf8))
            let lines = try require(code.diffLines)
            try expectEqual(lines.map(\.tone), [.header, .header, .header, .hunk, .context, .deletion, .addition])
            try expectEqual(lines.map(\.text), ["diff --git a/a b/a", "--- a/a", "+++ b/a", "@@ -1,2 +1,2 @@", " keep", "-old", "+new  "])
        }
    }

    func testTool() throws {
        func card(_ event: TranscriptEvent) throws -> ChatTool {
            guard case .tool(let tool) = ChatTurn(event).kind else { throw CheckFailure("Expected tool") }
            return tool
        }
        let json = #"""
        {"id":"edit","kind":"tool","tool":{"name":"future-tool","category":"new","status":"running",
          "input":{"z":[true,3],"a":"λ"},"result":{"diff":"-a\n+b","text":null}}}
        """#
        var event = try JSONDecoder().decode(TranscriptEvent.self, from: Data(json.utf8))
        let request = try card(event)
        try expectEqual(request.title, "future-tool")
        try expectEqual(request.phase, .request)
        let input = try JSONDecoder().decode(ToolValue.self, from: Data(try require(request.input).copyText.utf8))
        try expectEqual(input, .object(["a": .string("λ"), "z": .array([.bool(true), .number(3)])]))
        try expectEqual(request.diff?.copyText, "-a\n+b")
        try expectEqual(request.diff?.diffLines?.map(\.tone), [.deletion, .addition])
        event.tool?.status = "ok"
        event.tool?.result?.text = "  *literal*\r\n"
        try expectEqual(try card(event).phase, .result)
        try expectEqual(try card(event).output?.copyText, "  *literal*\r\n")
        event.tool?.result?.exit = 7
        try expectEqual(try card(event).phase, .error)
        event.tool = TranscriptTool(input: .string("\tinput\n"), status: "error")
        try expectEqual(try card(event).phase, .error)
        try expectEqual(try card(event).input?.copyText, "\tinput\n")
        let lines = String(repeating: "+λ\n", count: 5000), wide = String(repeating: "🪐", count: 100_000)
        event.tool = TranscriptTool(input: .string("short"), status: "ok", result: .init(text: wide, diff: lines))
        let large = try card(event)
        try expectEqual(large.input?.isShortened, false)
        let output = try require(large.output), diff = try require(large.diff)
        for (code, source) in [(output, wide), (diff, lines)] {
            try expectEqual(code.copyText, source)
            try expectTrue(code.isShortened && !code.displayText.isEmpty && source.hasPrefix(code.displayText))
            try expectTrue(code.displayText.utf8.count <= 16 * 1024)
        }
        try expectEqual(diff.diffLines?.count, 200)
        event.tool = TranscriptTool(result: .init(text: ""))
        try expectEqual(try card(event).phase, .result)
        event.tool = nil
        try expectEqual(try card(event).title, "Tool call")
        try expectEqual(try card(event).phase, .unknown)
    }

    func testBounds() throws {
        let long = String(repeating: "🐙", count: 100_000)
        let manyLines = String(repeating: "x\n", count: 5000)
        for source in [long, manyLines] {
            let turn = agent(source)
            try expectEqual(turn.blocks.map(\.content), [.literal(source)])
            try expectEqual(turn.copyText, source)
            try expectNil(ChatCode(source, language: "diff").diffLines)
        }
        let heading = "# x\n"
        let dense = agent(String(repeating: heading, count: 1000))
        try expectEqual(dense.blocks.count, 257)
        try expectEqual(dense.blocks.last?.content, .literal(String(repeating: heading, count: 744)))
        try expectEqual(Set(dense.blocks.map(\.id)).count, dense.blocks.count)
        let wide = String(repeating: "*abc* ", count: 2000)
        try expectEqual(agent(wide).blocks.first?.content, .paragraph(AttributedString(wide)))
        let table = "|A|B|\n|-|-|\n" + String(repeating: "|1|2|\n", count: 150)
        guard case .table(_, _, let rows) = agent(table).blocks.first?.content else { throw CheckFailure("Expected table") }
        try expectEqual(rows.count, 128)
        try expectEqual(agent(table).copyText, table)
    }
}
