import SwiftUI
import AppKit

// MARK: Move details

/// Move details (`wide`): the phase stepper, timings, events in `mono`, recovery commands with Copy, Close.
struct MoveDetailView: View {
    @Environment(\.dismiss) var dismiss
    let id: String
    var body: some View {
        ASheet("Move", subtitle: id, width: .wide, onCancel: { dismiss() }) {
            MoveDetailContent(id: id)
        } footer: {
            Spacer(minLength: Space.x8)
            AButton("Close", kind: .secondary, key: "⎋") { dismiss() }.keyboardShortcut(.cancelAction)
        }
    }
}

/// The body of the details sheet and of the move chip's hover popover.
struct MoveDetailContent: View {
    @Environment(AirshipStore.self) var store
    let id: String
    @State private var detail: MoveShow?
    var body: some View {
        VStack(alignment: .leading, spacing: Space.x16) {
            if let detail {
                MovePhaseStepper(detail: detail)
                let events = detail.events ?? []
                if !events.isEmpty {
                    VStack(alignment: .leading, spacing: Space.x4) {
                        ABlockLabel("Events")
                        ForEach(Array(events.enumerated()), id: \.offset) { _, e in
                            HStack(alignment: .firstTextBaseline, spacing: Space.x8) {
                                Text(Fmt.clock(e.ts)).textStyle(.monoCaption).foregroundStyle(P.text3).frame(width: 40, alignment: .leading)
                                Text(e.phase ?? "").textStyle(.monoCaption).foregroundStyle(P.text2).frame(width: 64, alignment: .leading).lineLimit(1)
                                Text(e.msg ?? e.status ?? "").textStyle(.monoCaption).foregroundStyle(P.text).lineLimit(1).truncationMode(.tail).help(e.msg ?? e.status ?? "")
                            }
                        }
                    }
                }
                let recovery = detail.recovery ?? []
                if !recovery.isEmpty {
                    VStack(alignment: .leading, spacing: Space.x8) {
                        ABlockLabel("Recovery")
                        // A recovery command is destructive and about to be copied: every flag stays visible, so the
                        // command wraps in a full-width mono block instead of middle-truncating in a chip.
                        ForEach(Array(recovery.enumerated()), id: \.offset) { _, r in
                            let command = r.command?.array.map { Shell.join($0.compactMap(\.string)) } ?? r.command?.string ?? ""
                            VStack(alignment: .leading, spacing: Space.x4) {
                                HStack(spacing: Space.x8) {
                                    Text(r.label ?? "Command").textStyle(.caption).foregroundStyle(P.text2).lineLimit(1)
                                    Spacer(minLength: Space.x8)
                                    AButton("Copy", kind: .quiet, size: .sm, key: Shortcuts.key(.copyCommand), help: "Copy the command") { copyText(command) }.chord(Shortcuts.key(.copyCommand))
                                }
                                MonoBlock(command)
                            }
                        }
                    }
                }
                if events.isEmpty, recovery.isEmpty, (detail.phases ?? []).isEmpty {
                    Text("No events yet").textStyle(.small).foregroundStyle(P.text3)
                }
            } else {
                LoadingBlock(inset: false)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .task { detail = await store.moveDetail(id) }
    }
}

/// A rail at full width, a three-column sequence in narrow sheets; phase names and timings stay whole.
struct MovePhaseStepper: View {
    let detail: MoveShow
    private var timings: [String: Int] {
        Dictionary((detail.phases ?? []).compactMap { p in p.name.map { ($0, p.ms ?? 0) } }, uniquingKeysWith: { a, _ in a })
    }
    private var failed: String? {
        detail.events?.last.flatMap { ["failed", "error", "fail"].contains($0.status ?? "") ? $0.phase : nil }
    }
    private var current: String? {
        guard failed == nil, let last = detail.events?.last,
              !["done", "ok", "complete", "completed"].contains(last.status ?? "") else { return nil }
        return last.phase
    }
    private var done: Set<String> { Set(timings.keys).subtracting([current, failed].compactMap { $0 }) }

    @State private var width: CGFloat = 600
    private var compact: Bool { width < 520 || MovePhase.order.count > 6 }

    var body: some View {
        Group { if compact { dots } else { fullRail } }
            .frame(maxWidth: .infinity, alignment: .leading)
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width = $0 }
            .accessibilityElement(children: .combine)
    }

    /// Dots plus the current (or failed, or last done) phase label only.
    private var dots: some View {
        let focus = failed ?? current ?? MovePhase.order.last(where: { done.contains($0) }) ?? MovePhase.order.first ?? ""
        return HStack(spacing: Space.x8) {
            HStack(spacing: Space.x4) {
                ForEach(MovePhase.order, id: \.self) { phase in
                    Circle().fill(phase == failed ? P.badDot : phase == current ? P.accent : done.contains(phase) ? P.okDot : P.text4).frame(width: 6, height: 6)
                }
            }
            Text(focus).textStyle(.caption).foregroundStyle(focus == failed ? P.badFg : P.text2).lineLimit(1)
            if let ms = timings[focus] { Text(ms >= 1000 ? String(format: "%.1f s", Double(ms) / 1000) : "\(ms) ms").textStyle(.monoCaption).foregroundStyle(P.text3) }
        }
    }

    private var fullRail: some View {
        ViewThatFits(in: .horizontal) {
            rail
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), alignment: .leading), count: 3), alignment: .leading, spacing: Space.x12) {
                ForEach(MovePhase.order, id: \.self) { phase in
                    HStack(spacing: Space.x6) {
                        mark(phase)
                        VStack(alignment: .leading, spacing: Space.x2) { label(phase); timing(phase) }
                    }
                }
            }
        }
    }

    private var rail: some View {
        HStack(alignment: .top, spacing: 0) {
            ForEach(MovePhase.order, id: \.self) { phase in
                VStack(spacing: Space.x4) { mark(phase); label(phase); timing(phase) }.frame(maxWidth: .infinity)
            }
        }
        .background(alignment: .topLeading) {
            GeometryReader { g in
                let step = g.size.width / CGFloat(MovePhase.order.count)
                let doneCount = CGFloat(MovePhase.order.lastIndex(where: { done.contains($0) }).map { $0 } ?? -1)
                ZStack(alignment: .leading) {
                    Rectangle().fill(P.border).frame(width: g.size.width - step, height: P.hairline)
                    if doneCount > 0 { Rectangle().fill(P.okDot).frame(width: step * doneCount, height: P.hairline) }
                }
                .offset(x: step / 2, y: 8)
            }
        }
    }
    private func label(_ phase: String) -> some View {
        Text(phase).textStyle(.caption)
            .foregroundStyle(phase == failed ? P.badFg : done.contains(phase) || phase == current ? P.text2 : P.text3)
            .lineLimit(1).fixedSize()
    }
    private func timing(_ phase: String) -> some View {
        Text(timings[phase].map { ms in ms >= 1000 ? String(format: "%.1f s", Double(ms) / 1000) : "\(ms) ms" } ?? " ")
            .textStyle(.monoCaption).foregroundStyle(P.text3).lineLimit(1).fixedSize()
    }
    private func mark(_ phase: String) -> some View {
        ZStack {
            if phase == failed { Circle().stroke(P.badDot, lineWidth: 1.5); Circle().fill(P.badDot).frame(width: 7, height: 7) }
            else if phase == current { ASpinner(size: 16, color: P.accent) }
            else if done.contains(phase) { Circle().stroke(P.okDot, lineWidth: 1.5); GlyphView(glyph: .check, size: .sm, color: P.okDot, lineWidth: 1.5) }
            else { Circle().stroke(P.text4, lineWidth: 1.25) }
        }
        .frame(width: 16, height: 16)
        .accessibilityLabel(phase + (phase == failed ? ", failed" : phase == current ? ", in progress" : done.contains(phase) ? ", done" : ", pending"))
    }
}
