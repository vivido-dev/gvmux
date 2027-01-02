import CryptoKit
import Foundation
import Network
import Security

struct Host: Codable, Identifiable, Hashable {
  let host: String
  let pin: String
  let token: String
  /// What the user calls this computer. Older pairings have none.
  var name: String?
  var id: String { pin }
  var device: String { String(token.prefix(16)) }

  static func invitation(_ data: Data) throws -> (Host, String) {
    struct Invite: Decodable { let host, pin, code: String }
    let v = try JSONDecoder().decode(Invite.self, from: data)
    let parts = v.host.components(separatedBy: ":")
    guard parts.count == 2, IPv4Address(parts[0]) != nil,
      let port = UInt16(parts[1]), port > 0, String(port) == parts[1],
      [v.pin, v.code].allSatisfy({ $0.utf8.count == 64 && $0.allSatisfy(\.isHexDigit) })
    else { throw URLError(.badURL) }
    return (Host(host: v.host, pin: v.pin, token: ""), v.code)
  }

  static func name(_ text: String?) -> String? {
    let name = (text ?? "").trimmingCharacters(in: .whitespacesAndNewlines).prefix(64)
    return name.isEmpty ? nil : String(name)
  }
  /// A label for every computer. Those with equal names also show their address.
  static func labels(_ hosts: [Host]) -> [Host.ID: String] {
    let count = Dictionary(hosts.map { ($0.name ?? $0.host, 1) }, uniquingKeysWith: +)
    return Dictionary(
      hosts.map { h in
        guard let name = h.name else { return (h.id, h.host) }
        return (h.id, count[name] == 1 ? name : "\(name) (\(h.host))")
      }, uniquingKeysWith: { first, _ in first })
  }
  /// Adds a computer. Pairing one again renews its access in place and keeps its name.
  static func adding(_ host: Host, to hosts: [Host]) -> [Host] {
    guard let i = hosts.firstIndex(where: { $0.id == host.id }) else { return hosts + [host] }
    var updated = hosts
    updated[i] = host
    updated[i].name = hosts[i].name ?? host.name
    return updated
  }

  static var query: [String: Any] {
    [
      kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: "dev.vivido.gvmux",
      kSecAttrAccount as String: "hosts",
    ]
  }
  static func load() -> [Host] {
    var q = query
    var result: CFTypeRef?
    q[kSecReturnData as String] = true
    guard SecItemCopyMatching(q as CFDictionary, &result) == errSecSuccess,
      let data = result as? Data
    else { return [] }
    return (try? JSONDecoder().decode([Host].self, from: data)) ?? []
  }
  static func save(_ hosts: [Host]) throws {
    let values: [String: Any] = [
      kSecValueData as String: try JSONEncoder().encode(hosts),
      kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
    ]
    let status = SecItemUpdate(query as CFDictionary, values as CFDictionary)
    if status == errSecItemNotFound {
      guard SecItemAdd(query.merging(values) { _, b in b } as CFDictionary, nil) == errSecSuccess
      else { throw URLError(.cannotCreateFile) }
    } else if status != errSecSuccess {
      throw URLError(.cannotWriteToFile)
    }
  }
}

private final class Pin: NSObject, URLSessionTaskDelegate {
  let fingerprint: String
  init(_ hash: String) { self.fingerprint = hash }
  func urlSession(_ session: URLSession, didReceive challenge: URLAuthenticationChallenge) async
    -> (URLSession.AuthChallengeDisposition, URLCredential?)
  {
    guard let trust = challenge.protectionSpace.serverTrust,
      let cert = (SecTrustCopyCertificateChain(trust) as? [SecCertificate])?.first,
      SHA256.hash(data: SecCertificateCopyData(cert) as Data).map({ String(format: "%02x", $0) })
        .joined() == fingerprint
    else { return (.cancelAuthenticationChallenge, nil) }
    return (.useCredential, URLCredential(trust: trust))
  }
  func urlSession(
    _ session: URLSession, task: URLSessionTask,
    willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest
  ) async -> URLRequest? { nil }
}

final class Connection: Sendable {
  let host: Host
  let session: URLSession
  init(_ host: Host) {
    self.host = host
    let config = URLSessionConfiguration.ephemeral
    config.urlCache = nil
    config.httpCookieStorage = nil
    session = URLSession(configuration: config, delegate: Pin(host.pin), delegateQueue: nil)
  }
  deinit { session.invalidateAndCancel() }

  private func request(_ path: String, socket: Bool) throws -> URLRequest {
    let scheme = socket ? "wss" : "https"
    guard let url = URL(string: "\(scheme)://\(host.host)/v1/\(path)") else {
      throw URLError(.badURL)
    }
    var req = URLRequest(url: url, timeoutInterval: path == "pair" ? 125 : 28)
    if !host.token.isEmpty {
      req.setValue("Bearer " + host.token, forHTTPHeaderField: "Authorization")
    }
    return req
  }

  func post(_ data: Data, path: String = "actions") async throws -> Data {
    var req = try request(path, socket: false)
    req.httpMethod = "POST"
    req.setValue("application/json", forHTTPHeaderField: "Content-Type")
    req.httpBody = data
    let (result, response) = try await session.data(for: req)
    guard (response as? HTTPURLResponse)?.statusCode == 200 else {
      throw URLError(.badServerResponse)
    }
    return result
  }

  func subscribe<T: Decodable & Sendable>(
    _ command: Command, as: T.Type, update: @MainActor @Sendable (T?) -> Void
  ) async {
    while !Task.isCancelled {
      do {
        let ws = session.webSocketTask(
          with: try request(command.op == "grid" ? "terminal" : "events", socket: true))
        ws.maximumMessageSize = 8 * 1024 * 1024
        ws.resume()
        defer { ws.cancel(with: .goingAway, reason: nil) }
        try await withTaskCancellationHandler {
          try await ws.send(
            .string(String(decoding: try JSONEncoder().encode(command), as: UTF8.self)))
          while !Task.isCancelled {
            guard case .string(let s) = try await ws.receive() else {
              throw URLError(.cannotDecodeContentData)
            }
            let value = try JSONDecoder().decode(T.self, from: Data(s.utf8))
            try Task.checkCancellation()
            await update(value)
          }
        } onCancel: {
          ws.cancel(with: .goingAway, reason: nil)
        }
      } catch {
        if Task.isCancelled { return }
        await update(nil)
        try? await Task.sleep(for: .seconds(2))
      }
    }
  }
}

struct Command: Encodable, Sendable {
  let op: String
  var session: String?
  var instance: String?
  var revision: UInt64?
  var tab: UInt64?
  var pane: UInt64?
  var text: String?
  var key: String?
  var modifiers: [String]?
  var identity: String?
  var status: String?
  var limit: Int?
  var history: Int?
}
struct Directory: Decodable {
  let sessions: [Session]
  func targets(on computer: Host.ID) -> [Target] {
    sessions.flatMap { s in
      s.layout.tabs.flatMap { t in
        t.panes.map { Target(computer: computer, session: s, tab: t, pane: $0) }
      }
    }
  }
}
struct Session: Decodable, Identifiable {
  let name: String
  let layout: Layout
  var id: String { layout.instance }
  struct Layout: Decodable {
    let instance: String
    let revision: UInt64
    let tabs: [Tab]
  }
}
struct Tab: Decodable, Identifiable {
  let id: UInt64
  let name: String?
  let panes: [Pane]
}
struct Pane: Decodable, Identifiable {
  let id: UInt64
  let name, title, program, directory: String?
  let agent: Agent?
  struct Agent: Decodable {
    let label, status: String
    let alias, message: String?
  }
}
struct Target: Identifiable {
  let computer: Host.ID
  let session: Session
  let tab: Tab
  let pane: Pane
  /// Includes the computer, because instances and numbers may be equal on two of them.
  var id: String { "\(computer)/\(session.id)/\(tab.id)/\(pane.id)" }
  var title: String {
    pane.agent?.alias ?? pane.agent?.label ?? pane.name ?? pane.title ?? pane.program ?? "Shell"
  }
  var location: String { "\(session.name)  /  \(tab.name ?? "Tab \(tab.id)")  /  Pane \(pane.id)" }
  func command(_ op: String) -> Command {
    Command(
      op: op, session: session.name, instance: session.id, revision: session.layout.revision,
      tab: tab.id, pane: pane.id)
  }
}
struct Conversation: Decodable {
  let identity, status: String?
  let items: [Item]?
  let earlier: Bool?
  struct Item: Decodable, Identifiable { let id, role, text, detail: String }
  var ready: Bool { identity != nil && (status == "idle" || status == "done") }
}
