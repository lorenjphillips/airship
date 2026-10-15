import XCTest
@testable import Airship

final class PaletteTests: XCTestCase {
    func testFuzzyRankAndNoUnrelatedMatch() {
        XCTAssertGreaterThan(PaletteScoring.score("plan", title: "planner", rest: ""), PaletteScoring.score("plan", title: "Open planner", rest: ""))
        XCTAssertEqual(PaletteScoring.score("rpc", title: "Restart product", rest: ""), 25)
        XCTAssertEqual(PaletteScoring.score("unattended", title: "Permissions", rest: "unattended modes"), 40)
        XCTAssertEqual(PaletteScoring.score("qzx", title: "Open terminal", rest: "unit"), 0)
    }
    /// Every text token reads at AA on the canvas and on cards.
    func testAllTextColorsMeetAAOnCanvasAndSurface() {
        for name in ["text", "text2", "text3", "accent", "accentText", "okFg", "warnFg", "badFg"] {
            let token = P.token(name)
            for surface in ["canvas", "surface", "sidebar"] {
                let bg = P.token(surface)
                XCTAssertGreaterThanOrEqual(P.contrast(token.dark, bg.dark), 4.5, "dark \(name) on \(surface)")
                XCTAssertGreaterThanOrEqual(P.contrast(token.light, bg.light), 4.5, "light \(name) on \(surface)")
            }
        }
    }
}
