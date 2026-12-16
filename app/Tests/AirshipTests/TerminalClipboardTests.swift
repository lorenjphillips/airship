import AppKit
import GhosttyTerminal
import GhosttyKit
import XCTest
@testable import Airship

private final class TerminalOutput: @unchecked Sendable {
    private let lock = NSLock()
    private var bytes = Data()
    func append(_ data: Data) { lock.lock(); defer { lock.unlock() }; bytes.append(data) }
    func take() -> String {
        lock.lock(); defer { lock.unlock() }
        defer { bytes.removeAll() }
        return String(decoding: bytes, as: UTF8.self)
    }
}

final class TerminalClipboardTests: XCTestCase {
    @MainActor
    func testGhosttyClipboardScrollAndPaste() async throws {
        guard ProcessInfo.processInfo.environment["AIRSHIP_GUI_TESTS"] == "1" else { throw XCTSkip("GUI leg: set AIRSHIP_GUI_TESTS=1") }
        _ = NSApplication.shared
        let board = NSPasteboard.general
        let saved = board.pasteboardItems?.map { item in
            item.types.compactMap { type in item.data(forType: type).map { (type, $0) } }
        } ?? []
        defer {
            board.clearContents()
            board.writeObjects(saved.map { entries in
                let item = NSPasteboardItem()
                for (type, data) in entries { item.setData(data, forType: type) }
                return item
            })
        }

        let output = TerminalOutput()
        let session = InMemoryTerminalSession(write: { output.append($0) }, resize: { _ in })
        let view = AirshipGhosttyView(frame: NSRect(x: 0, y: 0, width: 640, height: 400))
        let controller = AirshipTerminal.controller(fontSize: 12)
        XCTAssertNil(controller.lastConfigurationIssue)
        view.configuration = TerminalSurfaceOptions(backend: .inMemory(session))
        view.controller = controller
        let window = NSWindow(contentRect: view.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = view
        defer { view.controller = nil; window.contentView = nil }

        func settle() async throws {
            for _ in 0..<20 {
                controller.tick()
                try await Task.sleep(nanoseconds: 10_000_000)
            }
        }

        let text = "Airship clipboard — café 🛠"
        let encoded = Data(text.utf8).base64EncodedString()
        for selection in ["c", ""] {
            for ending in ["\u{7}", "\u{1b}\\"] {
                board.clearContents()
                board.setString("before", forType: .string)
                let count = board.changeCount
                for byte in "\u{1b}]52;\(selection);\(encoded)\(ending)".utf8 {
                    session.receive(Data([byte]))
                }
                try await settle()
                XCTAssertEqual(board.string(forType: .string), text)
                XCTAssertGreaterThan(board.changeCount, count)
                XCTAssertFalse(view.copySelectedTextToPasteboard())
                XCTAssertEqual(board.string(forType: .string), text)
            }
        }

        _ = output.take()
        session.receive("\u{1b}]52;c;?\u{7}")
        try await settle()
        XCTAssertFalse(output.take().contains(encoded), "Remote programs cannot read the Mac clipboard")

        session.receive("\u{1b}[?2004h")
        try await settle()
        _ = output.take()
        XCTAssertTrue(view.performBindingAction("paste_from_clipboard"))
        try await settle()
        XCTAssertEqual(output.take(), "\u{1b}[200~\(text)\u{1b}[201~")

        session.receive((1...200).map { "history-line-\($0)\r\n" }.joined())
        try await settle()
        func wheel(_ delta: Int32) throws {
            let cg = try XCTUnwrap(CGEvent(scrollWheelEvent2Source: nil, units: .line, wheelCount: 1,
                                           wheel1: delta, wheel2: 0, wheel3: 0))
            cg.flags = []
            view.scrollWheel(with: try XCTUnwrap(NSEvent(cgEvent: cg)))
        }
        let bottom = session.readViewportText()
        XCTAssertTrue(bottom?.contains("history-line-200") == true)
        try wheel(10)
        try await settle()
        XCTAssertNotEqual(session.readViewportText(), bottom, "Wheel-up must reveal local scrollback")
        view.performBindingAction("scroll_to_bottom")
        try await settle()
        XCTAssertEqual(session.readViewportText(), bottom)

        session.receive("\u{1b}[?1049h\u{1b}[?1007h")
        try await settle()
        XCTAssertFalse(view.isMouseCaptured)
        _ = output.take()
        try wheel(1)
        try wheel(-1)
        try await settle()
        XCTAssertEqual(output.take(), "", "Alternate scroll must never synthesize arrow keys")

        session.receive("\u{1b}[?1003h\u{1b}[?1006h")
        try await settle()
        XCTAssertTrue(view.isMouseCaptured)
        _ = output.take()
        try wheel(1)
        try wheel(-1)
        try await settle()
        let mouse = output.take()
        XCTAssertTrue(mouse.contains("\u{1b}[<64;"), "Wheel-up must reach the remote application")
        XCTAssertTrue(mouse.contains("\u{1b}[<65;"), "Wheel-down must reach the remote application")

        session.receive("\u{1b}[2J\u{1b}[HLOCAL-GHOSTTY-SELECTION")
        try await settle()
        _ = output.take()
        view.sendMousePos(x: 1, y: 5, modifiers: .shift)
        view.sendMouseButton(state: GHOSTTY_MOUSE_PRESS, button: GHOSTTY_MOUSE_LEFT, modifiers: .shift)
        view.sendMousePos(x: 300, y: 5, modifiers: .shift)
        view.sendMouseButton(state: GHOSTTY_MOUSE_RELEASE, button: GHOSTTY_MOUSE_LEFT, modifiers: .shift)
        try await settle()
        XCTAssertTrue(board.string(forType: .string)?.contains("LOCAL-GHOSTTY-SELECTION") == true)
        _ = output.take()

        controller.setTerminalConfiguration(TerminalConfiguration().fontSize(16))
        try await settle()
        XCTAssertTrue(session.readViewportText()?.contains("LOCAL-GHOSTTY-SELECTION") == true,
                      "Font zoom must preserve the live surface")
    }
}
