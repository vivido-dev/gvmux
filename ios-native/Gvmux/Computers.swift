import Foundation
import Observation

/// One paired computer and what it last reported.
@MainActor @Observable final class Computer: Identifiable {
  nonisolated let id: Host.ID
  let api: Connection
  fileprivate(set) var name = ""
  /// Missing while there is no connection.
  fileprivate(set) var directory: Directory?
  @ObservationIgnored fileprivate var feed: Task<Void, Never>?

  var targets: [Target] { directory?.targets(on: id) ?? [] }

  fileprivate init(_ host: Host) {
    id = host.id
    api = Connection(host)
  }
  fileprivate func disconnect() {
    feed?.cancel()
    feed = nil
    directory = nil
  }
}

/// All paired computers. Each has its own connection, so that losing one leaves the others alone.
@MainActor @Observable final class Computers {
  struct Change: Identifiable {
    let id = UUID()
    let computer: Host.ID
    let title, status, location: String
  }
  private(set) var all = [Computer]()
  private(set) var activity = [Change]()

  /// Follows exactly these hosts. One that is already followed keeps its connection.
  func follow(_ hosts: [Host], active: Bool) {
    let labels = Host.labels(hosts)
    let next = hosts.map { host in
      let computer =
        all.first {
          $0.id == host.id && $0.api.host.host == host.host && $0.api.host.token == host.token
        } ?? Computer(host)
      computer.name = labels[host.id] ?? host.host
      return computer
    }
    for old in all where !next.contains(where: { $0 === old }) { old.disconnect() }
    all = next
    activity.removeAll { change in !hosts.contains { $0.id == change.computer } }
    for computer in all {
      if !active {
        computer.disconnect()
      } else if computer.feed == nil {
        computer.feed = Task { [weak self, weak computer, api = computer.api] in
          await api.subscribe(Command(op: "sessions"), as: Directory.self) { next in
            guard !Task.isCancelled, let computer else { return }
            self?.receive(next, from: computer)
          }
        }
      }
    }
  }

  func receive(_ next: Directory?, from computer: Computer) {
    if computer.directory != nil, let next {
      let old = Dictionary(
        computer.targets.map { ($0.id, $0.pane.agent?.status) }, uniquingKeysWith: { _, new in new }
      )
      for row in next.targets(on: computer.id) {
        if let status = row.pane.agent?.status, (old[row.id] ?? nil) != status {
          activity.insert(
            Change(
              computer: computer.id, title: row.title, status: status, location: row.location),
            at: 0)
        }
      }
      activity = Array(activity.prefix(100))
    }
    computer.directory = next
  }

  /// The pane as it is now, and the computer to ask about it.
  func find(_ id: Target.ID) -> (Computer, Target)? {
    for computer in all {
      if let target = computer.targets.first(where: { $0.id == id }) { return (computer, target) }
    }
    return nil
  }

  /// Puts the computer in front of a location once there is more than one.
  func place(_ location: String, on computer: Host.ID) -> String {
    guard all.count > 1, let name = all.first(where: { $0.id == computer })?.name else {
      return location
    }
    return "\(name)  /  \(location)"
  }
}
