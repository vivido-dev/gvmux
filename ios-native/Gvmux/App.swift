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
  @State var computers = Computers()
  @State var adding = false
  @AppStorage("appearance") var appearance = 0
  var body: some View {
    Group {
      if hosts.isEmpty {
        pairing
      } else {
        Workspace(computers: computers, active: phase == .active) {
          settings.tabItem { Label("Settings", systemImage: "gearshape") }
        }.sheet(isPresented: $adding) { pairing }
      }
    }
    .onChange(of: hosts) { _, value in
      try? Host.save(value)
      follow()
    }
    .onChange(of: phase, initial: true) { follow() }
    .privacySensitive().overlay {
      if phase != .active { Color(uiColor: .systemBackground).ignoresSafeArea() }
    }
  }
  func follow() { computers.follow(hosts, active: phase == .active) }

  var settings: some View {
    NavigationStack {
      Form {
        Section("Computers") {
          ForEach(computers.all) { c in
            NavigationLink {
              if let host = hosts.first(where: { $0.id == c.id }) {
                ComputerSettings(host: host) { name in
                  guard let i = hosts.firstIndex(where: { $0.id == c.id }) else { return }
                  hosts[i].name = Host.name(name)
                } forget: {
                  hosts.removeAll { $0.id == c.id }
                }
              }
            } label: {
              ComputerLabel(computer: c)
            }
            .swipeActions {
              Button("Forget", role: .destructive) { hosts.removeAll { $0.id == c.id } }
            }
          }
          Button("Pair computer") { adding = true }
        }
        Picker("Appearance", selection: $appearance) {
          Text("System").tag(0)
          Text("Light").tag(1)
          Text("Dark").tag(2)
        }
      }.navigationTitle("Settings")
    }
  }
  var pairing: some View {
    Pairing { h in
      let updated = Host.adding(h, to: hosts)
      try Host.save(updated)
      hosts = updated
      adding = false
    }
  }
}

struct ComputerLabel: View {
  let computer: Computer
  var body: some View {
    HStack {
      Label(computer.name, systemImage: "desktopcomputer")
      Spacer()
      if computer.directory == nil { Text("Reconnecting…").foregroundStyle(.secondary) }
    }
  }
}

struct ComputerSettings: View {
  let host: Host
  let rename: (String) -> Void
  let forget: () -> Void
  @State var name = ""
  @Environment(\.dismiss) var dismiss
  var body: some View {
    Form {
      Section("Name") {
        TextField(host.host, text: $name).autocorrectionDisabled()
          .onSubmit { rename(name) }
      }
      Section("Address") { Text(host.host).textSelection(.enabled) }
      Section {
        Text(host.device).font(.system(.body, design: .monospaced)).textSelection(.enabled)
      } header: {
        Text("Current device")
      } footer: {
        Text("Revoke access on your computer with gvmux-server revoke followed by this ID.")
      }
      Button("Forget computer", role: .destructive) {
        dismiss()
        forget()
      }
    }
    .navigationTitle(host.name ?? host.host)
    .onAppear { name = host.name ?? "" }
    .onDisappear { rename(name) }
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
        let reply = try JSONDecoder().decode([String: String].self, from: result)
        guard let token = reply["token"] else { throw URLError(.badServerResponse) }
        try connected(
          Host(host: host.host, pin: host.pin, token: token, name: Host.name(reply["name"])))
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
  let computers: Computers
  let active: Bool
  @ViewBuilder let settings: Settings
  @State var search = ""
  @State var creating: Computer?
  @State var name = ""
  @State var failed: String?

  var body: some View {
    TabView {
      browser(true).tabItem { Label("Agents", systemImage: "sparkles") }
      browser(false).tabItem { Label("Sessions", systemImage: "terminal") }
      NavigationStack {
        List(computers.activity) { change in
          let place = computers.place(change.location, on: change.computer)
          Text("\(change.title) · \(change.status)\n\(place)")
        }
        .overlay {
          if computers.activity.isEmpty {
            ContentUnavailableView("No recent changes", systemImage: "clock")
          }
        }
        .navigationTitle("Activity")
      }.tabItem { Label("Activity", systemImage: "clock") }
      settings
    }
  }

  func browser(_ agents: Bool) -> some View {
    NavigationSplitView {
      List { if agents { agentRows } else { sessionRows } }
        .navigationTitle(agents ? "Agents" : "Sessions")
        .searchable(text: $search)
        .toolbar { newSession }
        .alert(
          "New session",
          isPresented: Binding(get: { creating != nil }, set: { _ in creating = nil }),
          presenting: creating
        ) { computer in
          TextField("Session name", text: $name)
          Button("Create") {
            act(Command(op: "create", session: name), on: computer)
            name = ""
          }.disabled(name.isEmpty)
          Button("Cancel", role: .cancel) {}
        } message: { computer in
          if computers.all.count > 1 { Text("On \(computer.name)") }
        }
        .alert(
          "Check \(failed ?? "the host") before trying again",
          isPresented: Binding(get: { failed != nil }, set: { _ in failed = nil })
        ) { Button("OK") {} }
    } detail: {
      ContentUnavailableView("Choose a pane", systemImage: "terminal")
    }
  }
  @ViewBuilder var newSession: some View {
    if computers.all.count > 1 {
      Menu("New session", systemImage: "plus") {
        ForEach(computers.all) { c in
          Button(c.name) { creating = c }.disabled(c.directory == nil)
        }
      }
    } else {
      Button("New session", systemImage: "plus") { creating = computers.all.first }
        .disabled(computers.all.first?.directory == nil)
    }
  }
  @ViewBuilder var agentRows: some View {
    let targets = computers.all.flatMap(\.targets)
    Section { ForEach(computers.all) { ComputerLabel(computer: $0).foregroundStyle(.secondary) } }
    ForEach(["blocked", "done", "working", "idle", "unknown"], id: \.self) { status in
      let rows = targets.filter { $0.pane.agent?.status == status && matches($0) }
      if !rows.isEmpty {
        Section(status == "blocked" ? "Needs attention" : status.capitalized) {
          ForEach(rows) { row($0) }
        }
      }
    }
    if computers.all.contains(where: { $0.directory != nil })
      && !targets.contains(where: { $0.pane.agent != nil })
    {
      Text("No agents detected. Start Claude Code or Codex in a vvmux pane.")
        .foregroundStyle(.secondary)
    }
  }
  var sessionRows: some View {
    ForEach(computers.all) { computer in
      Section { ComputerLabel(computer: computer).font(.headline) }
      ForEach(computer.directory?.sessions ?? []) { s in
        let rows = computer.targets.filter { $0.session.id == s.id && matches($0) }
        if search.isEmpty || !rows.isEmpty {
          Section(s.name) {
            ForEach(rows) { row($0) }
            Button("New tab") {
              act(Command(op: "tab", session: s.name, instance: s.id), on: computer)
            }
          }
        }
      }
    }
  }
  func matches(_ t: Target) -> Bool {
    search.isEmpty
      || (t.title + " " + computers.place(t.location, on: t.computer))
        .localizedCaseInsensitiveContains(search)
  }
  func row(_ t: Target) -> some View {
    NavigationLink {
      if let (computer, current) = computers.find(t.id) {
        Detail(
          api: computer.api, target: current,
          place: computers.place(current.location, on: computer.id), active: active
        ).id(current.id + String(current.session.layout.revision))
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
        Text(computers.place(t.location, on: t.computer)).font(.caption)
          .foregroundStyle(.secondary)
        if let message = t.pane.agent?.message { Text(message).lineLimit(2) }
      }.padding(.vertical, 4)
    }
  }
  func act(_ command: Command, on computer: Computer) {
    Task {
      do { _ = try await computer.api.post(JSONEncoder().encode(command)) } catch {
        failed = computer.name
      }
    }
  }
}
