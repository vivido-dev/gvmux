// Exercise the iOS networking code against the disposable host of mobile-smoke.sh.
import Foundation

private struct Input: Decodable {
  let target: Pane
  let marker: String
  let panes: Int
  struct Pane: Decodable {
    let session, instance: String
    let revision, tab, pane: UInt64
  }
}

private struct Screen: Decodable {
  let rows: [Row]
  struct Row: Decodable { let spans: [Span] }
  struct Span: Decodable {
    let text: String
    init(from decoder: Decoder) throws {
      var parts = try decoder.unkeyedContainer()
      _ = try parts.decode(Int.self)
      _ = try parts.decode(Bool.self)
      text = try parts.decode(String.self)
    }
  }
  var text: String { rows.map { $0.spans.map(\.text).joined() }.joined(separator: "\n") }
}

@main struct NativeSmoke {
  static func main() async throws {
    let data = FileHandle.standardInput.readDataToEndOfFile()
    let host = try JSONDecoder().decode(Host.self, from: data)
    let input = try JSONDecoder().decode(Input.self, from: data)
    let api = Connection(host)
    let result = try await api.post(JSONEncoder().encode(Command(op: "sessions")))
    let directory = try JSONDecoder().decode(Directory.self, from: result)
    guard directory.targets(on: host.id).count == input.panes else { exit(1) }

    let pane = input.target
    let grid = Command(
      op: "grid", session: pane.session, instance: pane.instance, revision: pane.revision,
      tab: pane.tab, pane: pane.pane)
    async let sessions: Void = api.subscribe(Command(op: "sessions"), as: Directory.self) { data in
      guard data?.targets(on: host.id).count == input.panes else { exit(1) }
      print("Native HTTPS and WSS passed.")
      withUnsafeCurrentTask { $0?.cancel() }
    }
    await sessions
    await api.subscribe(grid, as: Screen.self) { screen in
      guard let screen else { exit(1) }
      if screen.text.contains(input.marker) {
        print("The native client follows the same pane.")
        exit(0)
      }
    }
  }
}
