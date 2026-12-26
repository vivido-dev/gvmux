import XCTest

@testable import Gvmux

final class ContractTests: XCTestCase {
  func fixture<T: Decodable>(_ file: String) throws -> T {
    let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: file, withExtension: "json"))
    return try JSONDecoder().decode(T.self, from: Data(contentsOf: url))
  }
  func testIdentity() throws {
    let directory: Directory = try fixture("directory")
    XCTAssertEqual(directory.targets.map(\.id), ["first/1/1", "second/1/1"])
    XCTAssertEqual(directory.targets[1].command("key").revision, 8)
    XCTAssertEqual(directory.targets.first?.pane.agent?.status, "blocked")
    XCTAssertFalse(Conversation(identity: "id", status: "blocked", items: [], earlier: false).ready)
  }
  func testGrid() throws {
    let grid: Frame = try fixture("grid")
    XCTAssertEqual(String(grid.render(grid.rows[0]).characters), "你好 ")
    XCTAssertTrue(grid.rows[0].spans[1].cursor)
  }
  func testEndpoint() throws {
    let pin = String(repeating: "a", count: 64)
    func check(_ host: String) throws {
      _ = try Host.invitation(JSONEncoder().encode(["host": host, "pin": pin, "code": pin]))
    }
    try check("192.168.1.10:8080")
    XCTAssertThrowsError(try check("example.com:443/redirect"))
    XCTAssertThrowsError(try check("127.0.0.1:443@evil.com"))
  }
}
