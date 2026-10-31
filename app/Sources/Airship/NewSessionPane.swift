import SwiftUI

/// New is local conversation state; only Send or Start in Terminal creates a unit.
struct NewSessionPane: View {
    @Environment(AirshipStore.self) private var store
    @Bindable var session: SessionLaunch
    @State private var barHeight: CGFloat = 64
    var body: some View {
        GeometryReader { geometry in
        VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: Space.x12) {
                    if !session.pendingText.isEmpty {
                        Text(session.pendingText).textStyle(.body).foregroundStyle(P.text2).textSelection(.enabled)
                        Text("Starting session · message not yet accepted").textStyle(.caption).foregroundStyle(P.text3)
                    } else {
                        Text("What shall we work on?").font(.appSystem(size: 22, weight: .medium)).foregroundStyle(P.text)
                        Text("Send a message to get started.").textStyle(.body).foregroundStyle(P.text3)
                    }
                    Text(["New " + session.state.kind, RuntimeName.label(session.state.runtime), store.label(session.state.host), FileEntry.abbreviated(session.state.cwd)].filter { !$0.isEmpty }.joined(separator: " · "))
                        .textStyle(.caption).foregroundStyle(P.text3)
                }.frame(maxWidth: .infinity, minHeight: 200, alignment: .center).padding(Space.x24)
            }
            VStack(spacing: 0) {
                ChatPrompt(text: $session.text, autofocus: ShellState.shared.terminalAutofocus, enabled: !session.busy, onSend: { if store.canMutate(session.state.host) { Task { await store.launchDraft(session) } } })
                    .frame(height: 88).padding(.horizontal, 14).padding(.top, 8)
                if session.text.hasPrefix("/") {
                    Text("Commands are available after the session starts").textStyle(.caption).foregroundStyle(P.text3)
                }
                HStack(alignment: .bottom, spacing: 4) {
                    AIconButton("paperclip", size: .md, help: "Attach files after the session starts") {}.disabled(true).padding(10)
                    ScrollView(.vertical) {
                        SessionBar(session: session, composer: true)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { barHeight = $0 }
                    }
                    .frame(height: min(barHeight, max(64, geometry.size.height * 0.4)))
                    .frame(maxWidth: .infinity)
                    AIconButton("arrow.up", size: .md, active: !session.text.isEmpty, help: "Send and start session; Return") { Task { await store.launchDraft(session) } }
                        .disabled(session.busy || !store.canMutate(session.state.host) || session.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty).padding(10)
                }
            }.background(P.surface, in: RoundedRectangle(cornerRadius: 16, style: .continuous)).stroked(P.borderStrong, radius: 16)
                .padding(Space.x16)
        }.frame(width: geometry.size.width, height: geometry.size.height).background(P.canvas)
            .onChange(of: session.text) { _, _ in store.saveNewDraft(session) }
        }
    }
}
