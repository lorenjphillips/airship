import AirshipMobileCore
import SwiftUI

@MainActor
struct SessionDetail: View {
    let store: MobileStore
    let target: UnitReference
    @State private var outputOwner = UUID()
    @FocusState private var composing: Bool
    @Environment(\.dynamicTypeSize) private var typeSize

    private var key: WriteKey { .send(target) }
    private var unit: UnitStatus? { store.unit(target) }
    private var draft: Binding<String> {
        Binding(get: { store.draft(for: key) }, set: { store.setDraft($0, for: key) })
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                VStack(alignment: .leading, spacing: 8) {
                    Text(target.host).font(.subheadline).foregroundStyle(MobilePalette.secondary)
                    if let unit {
                        ActivityLabel(unit: unit)
                        PermissionLabel(permissions: unit.permissions ?? store.host(target.host)?.permissions)
                        if let blocked = unit.blocked {
                            Text(blocked.title).font(.headline).accessibilityAddTraits(.isHeader)
                            if let text = blocked.text, !text.isEmpty { Text(text).textSelection(.enabled) }
                            Text(blocked.guidance).font(.subheadline).foregroundStyle(MobilePalette.warning)
                        }
                    } else {
                        Text("Session no longer listed").foregroundStyle(MobilePalette.warning)
                    }
                    if store.host(target.host)?.acceptsWrites != true {
                        Text("Host unavailable · last known output").font(.subheadline).foregroundStyle(MobilePalette.warning)
                    }
                }
                if typeSize.isAccessibilitySize { composer }
                Text("Recent output").font(.headline).accessibilityAddTraits(.isHeader)
                if let issue = store.outputErrors[target] { IssueView(issue: issue) }
                if let output = store.outputs[target] {
                    if let lines = output.lines, !lines.isEmpty {
                        Text(lines.joined(separator: "\n"))
                            .font(.system(.body, design: .monospaced))
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(16)
                            .background(MobilePalette.inset, in: RoundedRectangle(cornerRadius: 12))
                    } else { Text("No recent output").foregroundStyle(MobilePalette.secondary) }
                    if let captured = output.captured_at {
                        (Text("Captured ") + Text(Date(timeIntervalSince1970: captured), style: .relative))
                            .font(.caption).monospacedDigit().foregroundStyle(MobilePalette.secondary)
                    }
                } else if store.loadingOutputs.contains(target) {
                    BusyLabel(text: "Loading output…")
                } else if store.outputErrors[target] == nil {
                    Text("No recent output").foregroundStyle(MobilePalette.secondary)
                }
            }
            .padding(20)
            .frame(maxWidth: 820, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
        .scrollDismissesKeyboard(.interactively)
        .background(MobilePalette.canvas)
        .navigationTitle(unit?.visibleTitle ?? target.unit)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button("Refresh output", systemImage: "arrow.clockwise") { Task { await store.loadOutput(target) } }
                    .disabled(store.loadingOutputs.contains(target) || !store.isForeground)
                    .frame(minWidth: 44, minHeight: 44)
            }
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            if !typeSize.isAccessibilitySize { composer }
        }
        .task(id: target) { await store.selectUnit(target, owner: outputOwner) }
        .onDisappear { store.unselectUnit(target, owner: outputOwner) }
        .refreshable { await store.loadOutput(target) }
    }

    private var composer: some View {
        VStack(alignment: .leading, spacing: 8) {
            Divider()
            TextField("Message…", text: draft, axis: .vertical)
                .lineLimit(2...6).textFieldStyle(.roundedBorder)
                .focused($composing).accessibilityLabel("Message to \(unit?.visibleTitle ?? target.unit)")
                .disabled(store.writeStates[key] == .sending)
            WriteFeedback(store: store, key: key)
            if !store.canSend(target) {
                Text(store.phase == .online ? "Sending unavailable for this session" : "Sending paused")
                    .font(.caption).foregroundStyle(MobilePalette.secondary)
            }
            Button {
                let text = store.draft(for: key), generation = store.generation
                Task {
                    guard store.generation == generation else { return }
                    if await store.send(to: target, text: text), store.generation == generation {
                        if store.draft(for: key).isEmpty { composing = false }
                        await store.loadOutput(target)
                    }
                }
            } label: {
                Text("Send").frame(maxWidth: .infinity, minHeight: 44)
            }
            .buttonStyle(.borderedProminent)
            .foregroundStyle(MobilePalette.onAccent)
            .disabled(!store.canSend(target) || !store.maySubmit(key) || store.draft(for: key).trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            .accessibilityHint("Queues the message when the session is busy.")
        }
        .padding(.horizontal, 16).padding(.bottom, 8)
        .frame(maxWidth: 820)
        .background(MobilePalette.surface)
    }
}
