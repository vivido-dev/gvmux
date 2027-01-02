import XCTest

@testable import Gvmux

final class ContractTests: XCTestCase {
  func fixture<T: Decodable>(_ file: String) throws -> T {
    let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: file, withExtension: "json"))
    return try JSONDecoder().decode(T.self, from: Data(contentsOf: url))
  }
  func testIdentity() throws {
    let directory: Directory = try fixture("directory")
    let targets = directory.targets(on: "pin")
    XCTAssertEqual(targets.map(\.id), ["pin/first/1/1", "pin/second/1/1"])
    XCTAssertEqual(targets[1].command("key").revision, 8)
    XCTAssertEqual(targets.first?.pane.agent?.status, "blocked")
    XCTAssertFalse(Conversation(identity: "id", status: "blocked", items: [], earlier: false).ready)
  }
  func testGrid() throws {
    let grid: Frame = try fixture("grid")
    XCTAssertEqual(String(grid.render(grid.rows[0]).characters), "你好 ")
    XCTAssertTrue(grid.rows[0].spans[1].cursor)
  }
  func testConversation() throws {
    let chat: Conversation = try fixture("chat")
    XCTAssertTrue(chat.ready)
    XCTAssertEqual(chat.items?.map(\.role), ["notice", "user", "tool", "agent"])
    XCTAssertEqual(chat.items?[2].detail, "ls\nREADME.md")
  }
  func testInput() throws {
    let url = try XCTUnwrap(
      Bundle(for: Self.self).url(forResource: "input", withExtension: "json"))
    let examples = try XCTUnwrap(
      JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    let accepted = try XCTUnwrap(examples["accepted"] as? [[String: Any]])
    let directory: Directory = try fixture("directory")
    let target = directory.targets(on: "pin")[0]
    func check(_ command: Command) throws {
      let sent = try XCTUnwrap(
        JSONSerialization.jsonObject(with: JSONEncoder().encode(command)) as? NSDictionary)
      let example = try XCTUnwrap(accepted.first { $0["op"] as? String == command.op })
      for (key, value) in example {
        XCTAssertEqual(sent[key] as? NSObject, value as? NSObject, "\(command.op) \(key)")
      }
    }
    var typing = target.command("typing")
    typing.text = "echo 你好"
    try check(typing)
    var key = target.command("key")
    key.key = "c"
    key.modifiers = ["Ctrl"]
    try check(key)
    let chat: Conversation = try fixture("chat")
    var prompt = target.command("prompt")
    (prompt.identity, prompt.status, prompt.text) = (chat.identity, chat.status, "Go on")
    try check(prompt)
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

  let studio = Host(host: "192.168.1.8:8844", pin: "a", token: "one", name: "studio")
  let laptop = Host(host: "192.168.1.9:8844", pin: "b", token: "two", name: "laptop")

  @MainActor func testComputersWithEqualNumbersStayApart() throws {
    let directory: Directory = try fixture("directory")
    let computers = Computers()
    computers.follow([studio, laptop], active: false)
    let (first, second) = (computers.all[0], computers.all[1])
    computers.receive(directory, from: first)
    computers.receive(directory, from: second)
    XCTAssertEqual(Set(computers.all.flatMap(\.targets).map(\.id)).count, 4)
    XCTAssertTrue(try XCTUnwrap(computers.find("b/first/1/1")).0.api === second.api)
    XCTAssertEqual(computers.place("api", on: "b"), "laptop  /  api")

    // Losing one computer hides only its own panes.
    computers.receive(nil, from: first)
    XCTAssertNil(computers.find("a/first/1/1"))
    XCTAssertNotNil(computers.find("b/first/1/1"))

    computers.follow([laptop], active: false)
    XCTAssertTrue(computers.all.first === second)
    XCTAssertEqual(computers.place("api", on: "b"), "api")
  }
  @MainActor func testActivityBelongsToItsComputer() throws {
    let before: Directory = try fixture("directory")
    let url = try XCTUnwrap(
      Bundle(for: Self.self).url(forResource: "directory", withExtension: "json"))
    let after = try JSONDecoder().decode(
      Directory.self,
      from: Data(
        String(contentsOf: url, encoding: .utf8).replacingOccurrences(of: "blocked", with: "done")
          .utf8))
    let computers = Computers()
    computers.follow([studio, laptop], active: false)
    for computer in computers.all { computers.receive(before, from: computer) }
    computers.receive(after, from: computers.all[1])
    XCTAssertEqual(computers.activity.map(\.computer), ["b"])
    XCTAssertEqual(computers.activity.first?.status, "done")
    computers.receive(after, from: computers.all[0])
    computers.follow([studio], active: false)
    XCTAssertEqual(computers.activity.map(\.computer), ["a"])
  }
  func testHostList() throws {
    // A list saved before computers had names.
    let old = try JSONDecoder().decode(
      [Host].self, from: Data(#"[{"host":"192.168.1.8:8844","pin":"a","token":"old"}]"#.utf8))
    XCTAssertEqual(Host.labels(old), ["a": "192.168.1.8:8844"])

    var hosts = Host.adding(studio, to: Host.adding(laptop, to: old))
    XCTAssertEqual(hosts.map(\.id), ["a", "b"])
    XCTAssertEqual(hosts[0].token, "one")
    hosts[0].name = "desk"
    hosts = Host.adding(studio, to: hosts)
    XCTAssertEqual(hosts[0].name, "desk")

    hosts[0].name = "laptop"
    XCTAssertEqual(
      Host.labels(hosts), ["a": "laptop (192.168.1.8:8844)", "b": "laptop (192.168.1.9:8844)"])
    XCTAssertNil(Host.name("  "))
    XCTAssertEqual(Host.name(String(repeating: "x", count: 99))?.count, 64)
  }
}
