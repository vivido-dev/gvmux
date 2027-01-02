// Exercise the iOS networking code against the disposable host from mobile-smoke.py.
import Foundation

@main struct NativeSmoke {
  static func main() async throws {
    let host = try JSONDecoder().decode(
      Host.self, from: FileHandle.standardInput.readDataToEndOfFile())
    let api = Connection(host)
    let result = try await api.post(JSONEncoder().encode(Command(op: "sessions")))
    let directory = try JSONDecoder().decode(Directory.self, from: result)
    guard directory.targets(on: host.id).count == 2 else { exit(1) }
    await api.subscribe(Command(op: "sessions"), as: Directory.self) { data in
      if data?.targets(on: host.id).count == 2 {
        print("Native HTTPS and WSS passed.")
        exit(0)
      }
      exit(1)
    }
  }
}
