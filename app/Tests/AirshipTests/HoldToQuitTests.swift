import XCTest
import AppKit
@testable import Airship

/// Hold ⌘Q to quit (system.md §3.19): a tap never quits, repeats never reach the menu bar, letting go cancels.
final class HoldToQuitTests: XCTestCase {
    func testOnlyPlainCommandQMatches() {
        XCTAssertTrue(QuitHold.matches("q", .command))
        XCTAssertTrue(QuitHold.matches("Q", [.command, .capsLock]))
        XCTAssertFalse(QuitHold.matches("q", [.command, .shift]), "⇧⌘Q is log out")
        XCTAssertFalse(QuitHold.matches("q", [.command, .option]))
        XCTAssertFalse(QuitHold.matches("q", []))
        XCTAssertFalse(QuitHold.matches("w", .command))
    }

    func testHoldCompletesOnlyAfterTheDuration() {
        var h = QuitHold()
        XCTAssertEqual(h.press(at: 10, isRepeat: false), .begin)
        XCTAssertEqual(h.press(at: 10.4, isRepeat: true), .swallow)
        XCTAssertFalse(h.complete(at: 10.5))
        XCTAssertTrue(h.complete(at: 10 + QuitHold.duration))
    }

    func testLettingGoCancels() {
        var h = QuitHold()
        XCTAssertEqual(h.release(), .pass, "nothing to cancel")
        _ = h.press(at: 1, isRepeat: false)
        XCTAssertEqual(h.release(), .cancel)
        XCTAssertFalse(h.complete(at: 5))
        XCTAssertEqual(h.press(at: 6, isRepeat: false), .begin, "a fresh press starts over")
    }

    func testARepeatWithoutAHoldIsSwallowed() {
        var h = QuitHold()
        XCTAssertEqual(h.press(at: 1, isRepeat: true), .swallow, "a stray repeat must not quit through the menu")
        XCTAssertNil(h.startedAt)
    }

    func testOnByDefault() {
        let d = UserDefaults.standard
        let saved = d.object(forKey: QuitHold.defaultsKey)
        d.removeObject(forKey: QuitHold.defaultsKey)
        defer { d.set(saved, forKey: QuitHold.defaultsKey) }
        XCTAssertTrue(MainActor.assumeIsolated { HoldToQuit.enabled })
    }
}
