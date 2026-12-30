import SwiftUI

@MainActor final class StreamRecovery {
    static let delays: [TimeInterval] = [0.4, 2, 6, 15]
    static let settled: TimeInterval = 20
    private var attempts = 0
    private var readySince: ContinuousClock.Instant?
    private var task: Task<Void, Never>?

    func began(reset: Bool) {
        readySince = nil
        if reset { attempts = 0 }
    }

    func receivedPage(at time: ContinuousClock.Instant = .now) {
        if readySince == nil { readySince = time }
    }

    func cancel() { task?.cancel(); task = nil }

    func schedule(_ work: @escaping @MainActor () async -> Void) -> Bool {
        if let readySince, ContinuousClock.now - readySince >= .seconds(Self.settled) { attempts = 0 }
        guard attempts < Self.delays.count else { return false }
        let delay = Self.delays[attempts]
        attempts += 1
        task?.cancel()
        task = Task { [weak self] in
            do { try await Task.sleep(for: .milliseconds(Int(delay * 1000))) } catch { return }
            self?.task = nil
            await work()
        }
        return true
    }
}

extension ChatSession {
    func recoverStream(_ target: TermTarget, store: AirshipStore) {
        guard store.active, store.sessionSurfaceVisible, contextSession == nil, failure?.error?.details?["resync"]?.bool != true,
              store.terminal?.id == target.id, !store.showsTerminal(target), store.unit(target.host, target.target)?.isAlive == true else { return }
        let waiting = failure
        let scheduled = recovery.schedule { [weak self, weak store] in
            guard let self, let store, self.ended, store.terminal?.id == target.id, !store.showsTerminal(target) else { return }
            await self.open(target, store: store, restarting: false)
        }
        if scheduled, waiting?.code == "internal" { failure = nil }
    }
}

extension AirshipStore {
    var editableWindowTitle: (TermTarget, Unit)? {
        guard !mock, pendingSession == nil, historyHit == nil, let target = terminal, !target.isPane,
              canMutate(target.host), let current = unit(target.host, target.target), current.isAlive, !current.isMoving,
              current.title_edit_supported == true, let shown = unitForDisplay(target),
              current.conversationBinding == shown.conversationBinding, current.session_id == shown.session_id else { return nil }
        return (target, current)
    }

    func displayTitle(_ target: TermTarget) -> String {
        if let hit = historyHit, hit.host == target.host, hit.unit == target.target { return hit.title ?? hit.unit }
        return unitForDisplay(target)?.visibleTitle ?? target.title
    }
    @discardableResult func rename(_ unit: Unit, host: String, to name: String, silent: Bool = true) async -> Envelope {
        guard mock || unit.title_edit_supported == true else {
            return .local("unsupported", "Title editing is unavailable on " + label(host), hint: "Update the Airship service on this host, then refresh.")
        }
        let args = ["title", unit.commandTarget] + (name.isEmpty ? ["--clear"] : [name]) + unit.conversationBinding.sendArguments + ["--expected-session", unit.session_id ?? ""]
        let result = await action(args, host: host, silent: silent)
        guard result.succeeded else { return result }
        if let index = frames[host]?.units?.firstIndex(where: { $0.commandTarget == unit.commandTarget && $0.conversationBinding == unit.conversationBinding && $0.session_id == unit.session_id }) {
            frames[host]?.units?[index].title = result.data?["unit"]?["title"]?.string ?? (name.isEmpty ? nil : name)
            frames[host]?.units?[index].title_source = result.data?["unit"]?["title_source"]?.string ?? (name.isEmpty ? nil : "manual")
        }
        return result
    }
}

struct ANoticeBar: ViewModifier {
    var tone: Tone = .warn
    func body(content: Content) -> some View {
        content
            .padding(.horizontal, Space.x12).padding(.vertical, Space.x8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(P.tone(tone).soft, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
            .padding(.horizontal, Space.x12).padding(.top, Space.x4).padding(.bottom, Space.x4)
    }
}

struct TerminalDialogBar: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    let unit: Unit
    let blocked: Blocked
    @State private var busy = false

    private var options: [String] { Array((blocked.options ?? []).prefix(4)) }
    private var primary: Int { options.firstIndex { $0.localizedCaseInsensitiveContains("(recommended)") } ?? 0 }

    var body: some View {
        HStack(spacing: Space.x8) {
            Image(systemName: blocked.kind == "trust" ? "lock.shield" : "questionmark.bubble").foregroundStyle(P.warnFg)
            VStack(alignment: .leading, spacing: 2) {
                Text(blocked.recoveryTitle(runtime: RuntimeName.label(unit.runtime ?? ""), host: store.label(term.host))).textStyle(.bodyMedium).foregroundStyle(P.text).lineLimit(1)
                if blocked.kind == "trust" { Text(ProjectPath.abbreviated(unit.dir ?? "")).textStyle(.monoCaption).foregroundStyle(P.text2).lineLimit(1).truncationMode(.head) }
            }
            .help(blocked.text ?? blocked.kindLabel)
            Spacer(minLength: Space.x8)
            ForEach(Array(options.enumerated()), id: \.offset) { index, option in
                AButton(Self.label(option), kind: AChoiceRow.isDestructive(option) ? .quiet : index == primary ? .primary : .secondary, size: .sm, help: option) { choose(index + 1) }
                    .disabled(busy)
            }
        }
        .modifier(ANoticeBar())
        .accessibilityElement(children: .contain)
        .accessibilityLabel(blocked.kindLabel)
    }

    static func label(_ option: String) -> String {
        var text = option.trimmingCharacters(in: .whitespaces)
        while let first = text.first, first.isNumber || first == "." || first == ")" || first == " " { text.removeFirst() }
        text = text.replacingOccurrences(of: "(recommended)", with: "", options: .caseInsensitive).trimmingCharacters(in: .whitespaces)
        if let comma = text.firstIndex(of: ","), text.distance(from: text.startIndex, to: comma) <= 4 {
            let rest = text[text.index(after: comma)...].trimmingCharacters(in: .whitespaces)
            let head = String(text[..<comma])
            text = rest.count <= 22 ? head + ", " + rest : head
        }
        return text.count > 30 ? String(text.prefix(29)) + "…" : text
    }

    private func choose(_ choice: Int) {
        guard !busy else { return }
        busy = true
        Task {
            await store.chooseDialog(host: term.host, target: term.target, blocked: blocked, choice: choice)
            busy = false
            NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
        }
    }
}
