import SwiftUI

// Marks (§3.9): the only non-text symbols besides the glyph set and the brand mark.

/// `CheckMark("fail")`: a 14 pt ring per grade — fail `badFg` + close, wait `warnFg` + clock hand,
/// warn `warnFg` + dot, info `text3` ring, pass `okFg` + check, pending `text4` ring, running an arc.
struct CheckMark: View {
    let grade: String
    init(_ grade: String?) { self.grade = grade ?? "info" }
    var body: some View {
        let side: CGFloat = 14
        ZStack {
            switch grade {
            case "running": ASpinner(size: side, color: P.accent)
            case "pending": Circle().stroke(P.text4, lineWidth: 1.25)
            default:
                Circle().stroke(color, lineWidth: 1.25)
                switch grade {
                case "fail": GlyphView(glyph: .close, size: .sm, color: color, lineWidth: 1.25).frame(width: 9, height: 9)
                case "wait": Path { p in p.move(to: CGPoint(x: 7, y: 3.5)); p.addLine(to: CGPoint(x: 7, y: 7)); p.addLine(to: CGPoint(x: 9.5, y: 8.5)) }
                        .stroke(color, style: StrokeStyle(lineWidth: 1.25, lineCap: .round, lineJoin: .round))
                case "warn": Circle().fill(color).frame(width: 4, height: 4)
                case "pass": GlyphView(glyph: .check, size: .sm, color: color, lineWidth: 1.5).frame(width: 9, height: 9)
                default: EmptyView()
                }
            }
        }
        .frame(width: side, height: side)
        .accessibilityLabel(grade)
    }
    private var color: Color {
        switch grade {
        case "fail": return P.badFg
        case "wait", "warn": return P.warnFg
        case "pass": return P.okFg
        default: return P.text3
        }
    }
}

/// `PermissionMark("unattended")`: a 7 pt mark always paired with its label (§3.9). Full Access is the only
/// one on a `warnSoft` pill. `stale` appends a 4 pt `warnDot` with the reason as its tooltip.
struct PermissionMark: View {
    let mode: String
    var showLabel = true
    var stale: String? = nil
    init(_ mode: String?, showLabel: Bool = true, stale: String? = nil) { self.mode = mode ?? "ask"; self.showLabel = showLabel; self.stale = stale }

    static func label(_ mode: String?) -> String {
        switch mode { case "auto": return "Auto-review"; case "unattended": return "Full Access"; default: return "Asks first" }
    }
    var body: some View {
        let unattended = mode == "unattended"
        HStack(spacing: Space.x4) {
            ZStack {
                switch mode {
                case "auto": Circle().fill(P.text3).frame(width: 7, height: 7)
                case "unattended": Circle().fill(P.warnFg).frame(width: 7, height: 7)
                default: Circle().stroke(P.text3, lineWidth: 1.25).frame(width: 7, height: 7)
                }
            }.frame(width: 10, height: 10)
            if showLabel { Text(Self.label(mode)).textStyle(.captionMedium).lineLimit(1).fixedSize() }
            if let stale { ADot(color: P.warnDot, size: 4).help(stale) }
        }
        .foregroundStyle(unattended ? P.warnFg : P.text2)
        .padding(.horizontal, unattended ? Space.x6 : 0).frame(height: 20)
        .background(unattended ? P.warnSoft : .clear, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
        .accessibilityLabel("Permissions: \(Self.label(mode))")
    }
}

