import AirshipMobileCore
import SwiftUI

@MainActor
struct SessionDetail: View {
    let store: MobileStore
    let target: UnitReference
    @State private var outputOwner = UUID()
    @FocusState private var composing: Bool
    @Environment(\.dynamicTypeSize) private var typeSize

    private var unit: UnitStatus? { store.unit(target) }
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
                DraftRecovery(store: store, destination: store.conversation(for: target))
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

    @ViewBuilder private var composer: some View {
        if let conversation = store.conversation(for: target) {
            switch store.composerMode(for: conversation) {
            case .readOnly(let reason):
                Text(reason).font(.subheadline).padding()
            case .takeoverRequired:
                VStack {
                    WriteFeedback(store: store, key: .send(conversation))
                    Text("This session is managed by automation. Take over to write a message.")
                    Button("Take over") { store.takeOver(conversation) }
                        .buttonStyle(.bordered)
                        .disabled(!store.canTakeOver(conversation))
                }.padding()
            case .editable:
                editor(conversation).id(conversation)
            }
        }
    }

    private func editor(_ conversation: ConversationReference) -> some View {
        let key = WriteKey.send(conversation)
        let draft = Binding(get: { store.draft(for: key) }, set: { store.setDraft($0, for: key) })
        return VStack(alignment: .leading, spacing: 8) {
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
                    if await store.send(to: conversation, text: text), store.generation == generation,
                       store.isSelected(conversation, owner: outputOwner) {
                        if store.draft(for: key).isEmpty { composing = false }
                        await store.loadOutput(target)
                    }
                }
            } label: {
                Text("Send").frame(maxWidth: .infinity, minHeight: 44)
            }
            .buttonStyle(.borderedProminent)
            .foregroundStyle(MobilePalette.onAccent)
            .disabled(!store.canSubmit(conversation))
            .accessibilityHint("Queues the message when the session is busy.")
        }
        .padding(.horizontal, 16).padding(.bottom, 8)
        .frame(maxWidth: 820)
        .background(MobilePalette.surface)
    }
}

@MainActor
struct DraftRecovery: View {
    let store: MobileStore
    let destination: ConversationReference?
    @State private var showing = false

    var body: some View {
        let drafts = store.recoverableDrafts
        if !drafts.isEmpty {
            Button("Recover drafts (\(drafts.count))", systemImage: "doc.text") { showing = true }
                .sheet(isPresented: $showing) {
                    NavigationStack {
                        List {
                            Text("Drafts stay in memory until you disconnect. Open an empty composer on the same host to restore one. Review it before sending.")
                            ForEach(drafts, id: \.self) { source in
                                Section(source.label) {
                                    Text(store.draft(for: .send(source))).textSelection(.enabled)
                                    WriteFeedback(store: store, key: .send(source))
                                    if let destination {
                                        Button("Restore to \(destination.label)") {
                                            if store.recover(source, into: destination) { showing = false }
                                        }.disabled(!store.canRecover(source, into: destination))
                                    }
                                    Button("Discard", role: .destructive) {
                                        store.discard(source)
                                        if store.recoverableDrafts.isEmpty { showing = false }
                                    }.disabled(!store.canDiscard(source))
                                }
                            }
                        }
                        .navigationTitle("Recover drafts")
                        .toolbar {
                            ToolbarItem(placement: .confirmationAction) {
                                Button("Done") { showing = false }
                            }
                        }
                    }
                }
        }
    }
}
