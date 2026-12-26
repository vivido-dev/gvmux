import SwiftUI
import VisionKit

@main struct GvmuxApp: App {
  @AppStorage("appearance") var appearance = 0
  var body: some Scene {
    WindowGroup {
      Root().tint(.teal).preferredColorScheme(
        appearance == 0 ? nil : appearance == 1 ? .light : .dark)
    }
  }
}

struct Root: View {
  @Environment(\.scenePhase) var phase
  @State var hosts = Host.load()
  @State var adding = false
  @AppStorage("appearance") var appearance = 0
  var body: some View {
    Group {
      if let host = hosts.first {
        Workspace(host: host, active: phase == .active) {
          NavigationStack {
            Form {
              Section("Computers") {
                ForEach(hosts) { h in
                  Button {
                    hosts = [h] + hosts.filter { $0.id != h.id }
                  } label: {
                    HStack {
                      Label(h.host, systemImage: "desktopcomputer")
                      Spacer()
                      if h == host { Image(systemName: "checkmark") }
                    }
                  }
                  .swipeActions {
                    Button("Forget", role: .destructive) { hosts.removeAll { $0.id == h.id } }
                  }
                }
                Button("Pair computer") { adding = true }
              }
              Section("Current device") {
                Text(host.device).font(.system(.body, design: .monospaced)).textSelection(.enabled)
                Text("Revoke access on your computer with gvmux-server revoke followed by this ID.")
                  .font(.footnote)
              }
              Picker("Appearance", selection: $appearance) {
                Text("System").tag(0)
                Text("Light").tag(1)
                Text("Dark").tag(2)
              }
            }.navigationTitle("Settings")
          }.tabItem { Label("Settings", systemImage: "gearshape") }
        }.id(host).sheet(isPresented: $adding) { pairing }
      } else {
        pairing
      }
    }
    .onChange(of: hosts) { _, value in try? Host.save(value) }
    .privacySensitive().overlay {
      if phase != .active { Color(uiColor: .systemBackground).ignoresSafeArea() }
    }
  }
  var pairing: some View {
    Pairing { h in
      let updated = [h] + hosts.filter { $0.id != h.id }
      try Host.save(updated)
      hosts = updated
      adding = false
    }
  }
}

struct Pairing: View {
  let connected: (Host) throws -> Void
  @State var value = ""
  @State var scanning = false
  @State var message = ""
  @State var waiting = false
  var body: some View {
    ScrollView {
      VStack(alignment: .leading, spacing: 20) {
        Image(systemName: "rectangle.connected.to.line.below").font(.system(size: 52))
          .foregroundStyle(.teal)
        Text("gvmux").font(.largeTitle.bold())
        Text("Connect your computer").font(.title2.bold())
        Text(
          "On your Mac, open Mobile devices in gvmux. Start the server, then choose Pair a device. On Linux, run the pairing command while the server is running."
        ).foregroundStyle(.secondary)
        Text("gvmux-server pair").font(.system(.body, design: .monospaced)).textSelection(.enabled)
          .padding().frame(maxWidth: .infinity, alignment: .leading).background(
            Color.teal.opacity(0.08), in: RoundedRectangle(cornerRadius: 12))
        if DataScannerViewController.isSupported {
          Button {
            scanning = true
          } label: {
            Label("Scan QR code", systemImage: "qrcode.viewfinder").frame(maxWidth: .infinity)
          }
          .buttonStyle(.borderedProminent).controlSize(.large)
        }
        SecureField("Paste pairing data", text: $value).textFieldStyle(.roundedBorder)
        Button("Connect") { pair() }.buttonStyle(.bordered).disabled(value.isEmpty)
        Text(message).font(.callout)
      }.disabled(waiting).frame(maxWidth: 460).padding(28)
    }.sheet(isPresented: $scanning) {
      Scanner { code in
        scanning = false
        value = code
        pair()
      }
    }
  }
  func pair() {
    guard !waiting else { return }
    waiting = true
    Task {
      defer {
        waiting = false
        value = ""
      }
      do {
        let (host, code) = try Host.invitation(Data(value.utf8))
        let id = String(
          UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased().prefix(16))
        message = "Confirm device \(id) on your computer."
        let result = try await Connection(host).post(
          JSONEncoder().encode(["code": code, "id": id]), path: "pair")
        guard let token = try JSONDecoder().decode([String: String].self, from: result)["token"]
        else { throw URLError(.badServerResponse) }
        try connected(Host(host: host.host, pin: host.pin, token: token))
      } catch { message = "Couldn’t pair. Check the network and request a new code." }
    }
  }
}
struct Scanner: UIViewControllerRepresentable {
  let scanned: (String) -> Void
  @MainActor final class Delegate: NSObject, DataScannerViewControllerDelegate {
    var callback: ((String) -> Void)?
    func dataScanner(
      _ scanner: DataScannerViewController, didAdd added: [RecognizedItem],
      allItems: [RecognizedItem]
    ) {
      if case .barcode(let code) = added.first, let text = code.payloadStringValue {
        scanner.stopScanning()
        callback?(text)
        callback = nil
      }
    }
  }
  func makeCoordinator() -> Delegate {
    let d = Delegate()
    d.callback = scanned
    return d
  }
  func makeUIViewController(context: Context) -> DataScannerViewController {
    let vc = DataScannerViewController(recognizedDataTypes: [.barcode(symbologies: [.qr])])
    vc.delegate = context.coordinator
    Task { try? vc.startScanning() }
    return vc
  }
  func updateUIViewController(_ vc: DataScannerViewController, context: Context) {}
}

struct Workspace<Settings: View>: View {
  let settings: Settings
  @State var api: Connection
  let active: Bool
  @State var directory: Directory?
  @State var activity = [String]()
  @State var search = ""
  @State var create = false
  @State var name = ""
  @State var failure = false
  init(host: Host, active: Bool, @ViewBuilder settings: () -> Settings) {
    self.settings = settings()
    _api = State(initialValue: Connection(host))
    self.active = active
  }

  var body: some View {
    TabView {
      browser(true).tabItem { Label("Agents", systemImage: "sparkles") }
      browser(false).tabItem { Label("Sessions", systemImage: "terminal") }
      NavigationStack {
        List(Array(activity.enumerated()), id: \.offset) { Text($0.element) }
          .overlay {
            if activity.isEmpty {
              ContentUnavailableView("No recent changes", systemImage: "clock")
            }
          }
          .navigationTitle("Activity")
      }.tabItem { Label("Activity", systemImage: "clock") }
      settings
    }
    .task(id: active) {
      guard active else {
        directory = nil
        return
      }
      await api.subscribe(Command(op: "sessions"), as: Directory.self) { next in
        if let previous = directory, let next {
          let old = Dictionary(
            previous.targets.map { ($0.id, $0.pane.agent?.status) },
            uniquingKeysWith: { _, new in new })
          for row in next.targets {
            if let status = row.pane.agent?.status, (old[row.id] ?? nil) != status {
              activity.insert("\(row.title) · \(status)\n\(row.location)", at: 0)
            }
          }
          activity = Array(activity.prefix(100))
        }
        directory = next
      }
    }
  }

  func browser(_ agents: Bool) -> some View {
    NavigationSplitView {
      List {
        Section {
          Label(directory == nil ? "Reconnecting…" : api.host.host, systemImage: "desktopcomputer")
            .foregroundStyle(.secondary)
        }
        if let directory {
          if agents {
            ForEach(["blocked", "done", "working", "idle", "unknown"], id: \.self) { status in
              Section(status == "blocked" ? "Needs attention" : status.capitalized) {
                ForEach(directory.targets.filter { $0.pane.agent?.status == status && matches($0) })
                { target in row(target) }
              }
            }
            if !directory.targets.contains(where: { $0.pane.agent != nil }) {
              Text("No agents detected. Start Claude Code or Codex in a vvmux pane.")
                .foregroundStyle(.secondary)
            }
          } else {
            ForEach(directory.sessions) { s in
              Section(s.name) {
                ForEach(directory.targets.filter { $0.session.id == s.id && matches($0) }) {
                  target in row(target)
                }
                Button("New tab") { act(Command(op: "tab", session: s.name, instance: s.id)) }
              }
            }
          }
        }
      }.navigationTitle(agents ? "Agents" : "Sessions")
        .searchable(text: $search)
        .toolbar { Button("New session", systemImage: "plus") { create = true } }
        .alert("New session", isPresented: $create) {
          TextField("Session name", text: $name)
          Button("Create") {
            act(Command(op: "create", session: name))
            name = ""
          }.disabled(name.isEmpty)
          Button("Cancel", role: .cancel) {}
        }
        .alert("Check the host before trying again", isPresented: $failure) { Button("OK") {} }
    } detail: {
      ContentUnavailableView("Choose a pane", systemImage: "terminal")
    }
  }
  func matches(_ t: Target) -> Bool {
    search.isEmpty || (t.title + " " + t.location).localizedCaseInsensitiveContains(search)
  }
  func row(_ t: Target) -> some View {
    NavigationLink {
      if let current = directory?.targets.first(where: { $0.id == t.id }) {
        Detail(api: api, target: current, active: active).id(
          current.id + String(current.session.layout.revision))
      } else {
        ContentUnavailableView("Pane unavailable", systemImage: "wifi.slash")
      }
    } label: {
      VStack(alignment: .leading, spacing: 5) {
        HStack {
          Circle().fill(t.pane.agent?.status == "blocked" ? .orange : .teal).frame(
            width: 8, height: 8)
          Text(t.title).font(.headline)
        }
        Text(t.location).font(.caption).foregroundStyle(.secondary)
        if let message = t.pane.agent?.message { Text(message).lineLimit(2) }
      }.padding(.vertical, 4)
    }
  }
  func act(_ command: Command) {
    Task { do { _ = try await api.post(JSONEncoder().encode(command)) } catch { failure = true } }
  }
}
