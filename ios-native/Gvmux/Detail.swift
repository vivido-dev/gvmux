import SwiftUI

struct Frame: Decodable {
  let full: Bool
  let history: Int
  let rows: [Line]
  let styles: [Style]
  struct Line: Decodable {
    let index: Int
    let spans: [Span]
  }
  struct Span: Decodable {
    let style: Int
    let cursor: Bool
    let text: String
    init(from decoder: Decoder) throws {
      var values = try decoder.unkeyedContainer()
      style = try values.decode(Int.self)
      cursor = try values.decode(Bool.self)
      text = try values.decode(String.self)
    }
  }
  struct Style: Decodable {
    let foreground, background: Ink
    let attributes: [String]
  }
  struct Ink: Decodable {
    let index, red, green, blue: Int?
    func color(_ fallback: Color) -> Color {
      if let red, let green, let blue {
        return Color(red: Double(red) / 255, green: Double(green) / 255, blue: Double(blue) / 255)
      }
      guard let n = index, (0...255).contains(n) else { return fallback }
      let basic: [Color] = [
        .black, .red, .green, .yellow, .blue, .purple, .cyan, .white, .gray, .pink, .mint, .orange,
        .indigo, .purple, .teal, .white,
      ]
      if n < 16 { return basic[n] }
      if n >= 232 { return Color(white: Double(8 + (n - 232) * 10) / 255) }
      func value(_ v: Int) -> Double { v == 0 ? 0 : Double(55 + 40 * v) / 255 }
      return Color(
        red: value((n - 16) / 36), green: value((n - 16) / 6 % 6), blue: value((n - 16) % 6))
    }
  }
  func render(_ line: Line) -> AttributedString {
    var row = AttributedString()
    for span in line.spans where styles.indices.contains(span.style) {
      let s = styles[span.style]
      var part = AttributedString(span.text)
      let invert = s.attributes.contains("inverse") != span.cursor
      let fg = s.foreground.color(.white)
      let bg = s.background.color(.black)
      part.foregroundColor = invert ? bg : fg
      part.backgroundColor = invert ? fg : bg
      row += part
    }
    return row
  }
}

struct Detail: View {
  let api: Connection
  let target: Target
  let place: String
  let active: Bool
  @State var terminal = false
  @State var chat: Conversation?
  @State var limit = 50
  @State var lines = [Int: AttributedString]()
  @State var history = 0
  @State var fontSize = 13.0
  @State var ready = false
  @State var sending = false
  @State var draft = ""
  @State var ctrl = false
  @State var warning = false
  @State var focus = false
  @State var alt = false
  var screen: Bool { terminal || target.pane.agent == nil }
  @Environment(\.scenePhase) var phase
  var body: some View {
    VStack(spacing: 8) {
      Text(place).font(.caption).foregroundStyle(.secondary).lineLimit(1)
      if target.pane.agent != nil {
        Picker("View", selection: $terminal) {
          Text("Chat").tag(false)
          Text("Terminal").tag(true)
        }
        .pickerStyle(.segmented).padding(.horizontal)
      }
      if !ready { Text("Connecting…").font(.caption) }
      if screen { grid } else { conversation }
    }
    .onChange(of: screen) {
      draft = ""
      ready = false
      ctrl = false
      alt = false
    }
    .navigationTitle(target.title).navigationBarTitleDisplayMode(.inline)
    .toolbar { Button("Focus on host") { focus = true } }
    .confirmationDialog("Move everyone to this pane?", isPresented: $focus) {
      Button("Focus pane") { send(target.command("focus")) }
    }
    .alert("Outcome unknown", isPresented: $warning) {
      Button("OK") {}
    } message: {
      Text("Check the host before sending again.")
    }
    .task(id: "\(active)-\(screen)-\(limit)-\(phase == .active)") {
      ready = false
      chat = nil
      lines.removeAll()
      guard active && phase == .active else { return }
      if screen {
        await api.subscribe(target.command("grid"), as: Frame.self) { frame in
          ready = frame != nil
          guard let frame else {
            lines.removeAll()
            return
          }
          if frame.full { lines.removeAll() }
          history = frame.history
          for line in frame.rows { lines[line.index] = frame.render(line) }
        }
      } else {
        var cmd = target.command("chat")
        cmd.limit = limit
        await api.subscribe(cmd, as: Conversation.self) { value in
          ready = value != nil
          if chat?.identity != value?.identity { draft = "" }
          chat = value
        }
      }
    }
  }
  @ViewBuilder var conversation: some View {
    if let items = chat?.items {
      ScrollView {
        LazyVStack(alignment: .leading, spacing: 16) {
          if chat?.earlier == true { Button("Load earlier") { limit = min(500, limit * 2) } }
          ForEach(items) { item in
            if item.role == "tool" {
              DisclosureGroup(item.text) {
                Text(item.detail).font(.system(.caption, design: .monospaced))
              }
            } else {
              let mine = item.role == "user"
              Text(
                (try? AttributedString(
                  markdown: item.text,
                  options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)))
                  ?? AttributedString(item.text)
              )
              .padding(mine ? 12 : 0).background(
                mine ? Color.teal.opacity(0.14) : .clear, in: RoundedRectangle(cornerRadius: 14)
              )
              .frame(maxWidth: .infinity, alignment: mine ? .trailing : .leading)
            }
          }
        }.padding().textSelection(.enabled)
      }.defaultScrollAnchor(.bottom)
      if chat?.ready == true {
        HStack {
          TextField("Message agent", text: $draft, axis: .vertical).lineLimit(1...6).textFieldStyle(
            .roundedBorder)
          Button("Send", systemImage: "arrow.up.circle.fill") {
            var cmd = target.command("prompt")
            cmd.identity = chat?.identity
            cmd.status = chat?.status
            cmd.text = draft
            send(cmd)
          }.font(.title).disabled(draft.isEmpty)
        }.padding().disabled(sending || !ready)
      } else {
        Button(chat?.status == "blocked" ? "Answer in terminal" : "Open terminal") {
          terminal = true
        }
      }
    } else if ready {
      ContentUnavailableView(
        "Conversation unavailable", systemImage: "text.bubble",
        description: Text("Install the agent’s vvmux plugin or open the terminal."))
    } else {
      Spacer()
    }
  }
  var grid: some View {
    VStack {
      ScrollView([.horizontal, .vertical]) {
        VStack(alignment: .leading, spacing: 0) {
          ForEach(lines.keys.sorted(), id: \.self) { i in
            Text(lines[i] ?? AttributedString()).lineLimit(1)
          }
        }.font(.system(size: fontSize, design: .monospaced)).textSelection(.enabled).padding(6)
      }.defaultScrollAnchor(.bottomLeading).background(Color.black)
        .gesture(
          MagnifyGesture().onEnded { fontSize = min(28, max(7, fontSize * $0.magnification)) })
      ScrollView(.horizontal, showsIndicators: false) {
        HStack {
          Button("History") { loadHistory() }.disabled(history == 0)
          Button(ctrl ? "Ctrl ✓" : "Ctrl") { ctrl.toggle() }
          Button(alt ? "Alt ✓" : "Alt") { alt.toggle() }
          ForEach(["Esc", "Tab", "↑", "↓", "←", "→", "Backspace", "Enter"], id: \.self) { key in
            Button(key) {
              sendKey(
                ["Esc": "Escape", "↑": "Up", "↓": "Down", "←": "Left", "→": "Right"][key] ?? key)
            }
          }
        }.buttonStyle(.bordered)
      }
      HStack {
        TextField("Type or paste", text: $draft).textInputAutocapitalization(.never)
          .autocorrectionDisabled().textFieldStyle(.roundedBorder).onSubmit { type() }
        Button("Type") { type() }.disabled(draft.isEmpty)
        Button("Paste") {
          var c = target.command("paste")
          c.text = draft
          send(c)
        }.disabled(draft.isEmpty)
      }
    }.padding(.horizontal, 8).disabled(!ready || sending)

  }
  func type() {
    if ctrl || alt || draft.isEmpty {
      sendKey(draft.isEmpty ? "Enter" : draft)
    } else {
      var c = target.command("typing")
      c.text = draft
      send(c)
    }
  }
  func sendKey(_ key: String) {
    var c = target.command("key")
    c.key = key
    c.modifiers = (ctrl ? ["Ctrl"] : []) + (alt ? ["Alt"] : [])
    ctrl = false
    alt = false
    send(c)
  }
  func send(_ c: Command) {
    guard active && phase == .active && ready && !sending else { return }
    sending = true
    Task {
      defer { sending = false }
      do {
        _ = try await api.post(JSONEncoder().encode(c))
        if c.text != nil || c.key == draft { draft = "" }
      } catch { warning = true }
    }
  }
  func loadHistory() {
    var c = target.command("grid")
    c.history = min(100, history)
    Task {
      if let data = try? await api.post(JSONEncoder().encode(c)),
        let frame = try? JSONDecoder().decode(Frame.self, from: data)
      {
        for line in frame.rows { lines[line.index] = frame.render(line) }
      }
    }
  }
}
