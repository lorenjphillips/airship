import XCTest
import AppKit
@testable import Airship

final class ChatPolishTests: XCTestCase {
    func testDialogKeysAreScopedAndNeverMenuEquivalents() {
        let ids: [ShortcutID] = [.dialogChoice, .dialogNext, .dialogPrevious, .dialogConfirm, .dialogComposer]
        for id in ids {
            let shortcut = Shortcuts.find(id)
            XCTAssertEqual(shortcut.scope, .dialog)
            XCTAssertFalse(shortcut.bindsInMenu)
        }
        XCTAssertEqual(Shortcuts.find(.dialogChoice).chord?.digitRange, 1...9)
        XCTAssertEqual(Shortcuts.find(.dialogComposer).chord, Chord("⎋", []))
    }

    func testAnswerNumbersNeverMatchCommandOrShiftDigits() {
        let chord = Shortcuts.find(.dialogChoice).chord!
        for flags: NSEvent.ModifierFlags in [[], .command, .shift] {
            let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags,
                                        timestamp: 0, windowNumber: 0, context: nil, characters: "9",
                                        charactersIgnoringModifiers: "9", isARepeat: false, keyCode: 25)!
            XCTAssertEqual(chord.match(event), flags.isEmpty ? 9 : nil)
        }
    }

    func testNegativeAnswersDoNotColorUnrelatedWords() {
        for label in ["No", "No, deny this request", "Deny", "Cancel this request"] {
            XCTAssertTrue(AChoiceRow.isDestructive(label))
        }
        for label in ["Notify the team", "Yes, no further prompts", "Review cancellation"] {
            XCTAssertFalse(AChoiceRow.isDestructive(label))
        }
    }
}
