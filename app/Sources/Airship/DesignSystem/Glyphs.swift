import SwiftUI

/// The hairline glyph set (§2.8): paths at 1.5 pt with round caps in a 12 pt (`sm`) or 16 pt (`md`) box.
/// No SF Symbols anywhere; these appear only in icon buttons, inputs and list affordances.
enum Glyph: String, CaseIterable, Identifiable {
    case chevronRight, chevronDown, chevronLeft, close, more, search, plus, minus, check, arrowRight, arrowUp, arrowDown, info, refresh, folder, file, sidebar, external, clock

    var id: String { rawValue }

    /// Strokes in a unit square (0…1, y down).
    func path(in box: CGRect) -> Path {
        var p = Path()
        func pt(_ x: CGFloat, _ y: CGFloat) -> CGPoint { CGPoint(x: box.minX + x * box.width, y: box.minY + y * box.height) }
        func line(_ a: (CGFloat, CGFloat), _ b: (CGFloat, CGFloat)) { p.move(to: pt(a.0, a.1)); p.addLine(to: pt(b.0, b.1)) }
        func poly(_ pts: [(CGFloat, CGFloat)]) { guard let f = pts.first else { return }; p.move(to: pt(f.0, f.1)); for q in pts.dropFirst() { p.addLine(to: pt(q.0, q.1)) } }
        func circle(_ cx: CGFloat, _ cy: CGFloat, _ r: CGFloat) { p.addEllipse(in: CGRect(x: box.minX + (cx - r) * box.width, y: box.minY + (cy - r) * box.height, width: 2 * r * box.width, height: 2 * r * box.height)) }
        switch self {
        case .chevronRight: poly([(0.38, 0.25), (0.63, 0.5), (0.38, 0.75)])
        case .chevronLeft: poly([(0.62, 0.25), (0.37, 0.5), (0.62, 0.75)])
        case .chevronDown: poly([(0.25, 0.38), (0.5, 0.63), (0.75, 0.38)])
        case .close: line((0.25, 0.25), (0.75, 0.75)); line((0.75, 0.25), (0.25, 0.75))
        case .more: for x in [0.22, 0.5, 0.78] as [CGFloat] { circle(x, 0.5, 0.06) }
        case .search: circle(0.44, 0.44, 0.26); line((0.63, 0.63), (0.84, 0.84))
        case .plus: line((0.5, 0.2), (0.5, 0.8)); line((0.2, 0.5), (0.8, 0.5))
        case .minus: line((0.2, 0.5), (0.8, 0.5))
        case .check: poly([(0.22, 0.52), (0.42, 0.72), (0.78, 0.3)])
        case .arrowRight: line((0.2, 0.5), (0.8, 0.5)); poly([(0.55, 0.25), (0.8, 0.5), (0.55, 0.75)])
        case .arrowUp: line((0.5, 0.8), (0.5, 0.2)); poly([(0.25, 0.45), (0.5, 0.2), (0.75, 0.45)])
        case .arrowDown: line((0.5, 0.2), (0.5, 0.8)); poly([(0.25, 0.55), (0.5, 0.8), (0.75, 0.55)])
        case .info: circle(0.5, 0.5, 0.42); line((0.5, 0.46), (0.5, 0.72)); circle(0.5, 0.3, 0.035)
        case .refresh:
            p.addArc(center: pt(0.5, 0.5), radius: 0.32 * box.width, startAngle: .degrees(-30), endAngle: .degrees(250), clockwise: false)
            poly([(0.62, 0.12), (0.78, 0.32), (0.56, 0.4)])
        case .folder: poly([(0.12, 0.3), (0.12, 0.8), (0.88, 0.8), (0.88, 0.38), (0.5, 0.38), (0.42, 0.24), (0.16, 0.24), (0.12, 0.3)])
        case .file: poly([(0.24, 0.12), (0.58, 0.12), (0.78, 0.32), (0.78, 0.88), (0.24, 0.88), (0.24, 0.12)]); poly([(0.58, 0.12), (0.58, 0.32), (0.78, 0.32)])
        case .sidebar: p.addRoundedRect(in: CGRect(x: box.minX + 0.12 * box.width, y: box.minY + 0.2 * box.height, width: 0.76 * box.width, height: 0.6 * box.height), cornerSize: CGSize(width: 0.08 * box.width, height: 0.08 * box.width)); line((0.4, 0.2), (0.4, 0.8))
        case .external: poly([(0.55, 0.2), (0.8, 0.2), (0.8, 0.45)]); line((0.8, 0.2), (0.45, 0.55)); poly([(0.42, 0.28), (0.2, 0.28), (0.2, 0.8), (0.72, 0.8), (0.72, 0.58)])
        case .clock: circle(0.5, 0.5, 0.4); poly([(0.5, 0.26), (0.5, 0.5), (0.68, 0.6)])
        }
        return p
    }
}

enum GlyphSize { case sm, md
    var points: CGFloat { Space.scaled(self == .sm ? 12 : 16) }
}

/// Draws a glyph in `color` (default `text2`); callers switch to `text` on hover.
struct GlyphView: View {
    let glyph: Glyph
    var size: GlyphSize = .md
    var color: Color = P.text2
    var lineWidth: CGFloat = 1.5
    var body: some View {
        let side = size.points
        glyph.path(in: CGRect(x: 0, y: 0, width: side, height: side))
            .stroke(color, style: StrokeStyle(lineWidth: lineWidth, lineCap: .round, lineJoin: .round))
            .frame(width: side, height: side)
            .accessibilityHidden(true)
    }
}

/// The working arc: a 100° stroke orbiting at `m.spin`; a pulse under Reduce Motion.
struct ASpinner: View {
    var size: CGFloat = 12
    var color: Color = P.accent
    var dashed = false
    @State private var turning = false
    @State private var pulsing = false
    var body: some View {
        Circle().trim(from: 0, to: dashed ? 0.55 : 0.28)
            .stroke(color, style: StrokeStyle(lineWidth: 1.5, lineCap: .round, dash: dashed ? [2, 3] : []))
            .frame(width: size, height: size)
            .rotationEffect(.degrees(turning ? 360 : 0))
            .opacity(Motion.reduced ? (pulsing ? 1 : 0.5) : 1)
            .onAppear {
                if Motion.reduced { withAnimation(Motion.pulse) { pulsing = true } }
                else { withAnimation(Motion.spin) { turning = true } }
            }
            .accessibilityLabel("Working")
    }
}

/// A 6–7 pt dot; `pulse` for the reconnecting indicator.
struct ADot: View {
    var color: Color = P.text3
    var size: CGFloat = 7
    var pulse = false
    @State private var dim = false
    var body: some View {
        Circle().fill(color).frame(width: size, height: size)
            .opacity(pulse && dim ? 0.5 : 1)
            .onAppear { if pulse { withAnimation(Motion.pulse) { dim = true } } }
    }
}
