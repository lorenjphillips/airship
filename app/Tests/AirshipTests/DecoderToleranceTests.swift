import XCTest
@testable import Airship
final class DecoderToleranceTests: XCTestCase {
  func testLenient() throws {
    let u = try JSONDecoder().decode(Unit.self, from: Data(#"{"name":"x","ctx_tokens":"oops","since":5,"unknown":1}"#.utf8))
    XCTAssertEqual(u.name, "x"); XCTAssertNil(u.ctx_tokens); XCTAssertEqual(u.since, 5)
    let d = try JSONDecoder().decode(Decision.self, from: Data(#"{"id":"d-1","question":7}"#.utf8))
    XCTAssertNil(d.question)
  }
}
