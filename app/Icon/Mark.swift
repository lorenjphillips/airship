// The airship mark, "Apex": a solid capital A whose apex is lifted clear of the legs (brand/README.md,
// docs/design/system.md §4). One geometry table drives everything that draws it: the icon renderer
// (`Icon/render.swift`, compiled together with this file), the app header and About screen (this file is
// symlinked into `Sources/Airship/DesignSystem/BrandMark.swift`), and the hand-authored SVGs under `brand/`.
// Coordinates are a 24-unit grid, origin top-left, y down. Never redraw the mark from a PNG.
import CoreGraphics
import Foundation
#if canImport(SwiftUI)
import SwiftUI
#endif

enum BrandMark {
    /// The variants of the mark. `standard` is the brand mark; `small` widens the gap and the legs so three
    /// pixel rows (apex, gap, crossbar) survive at 16 pt in chrome; `tiny` is for the 16 and 32 px icon reps,
    /// where the mark is under 11 px tall: the cut is at least two device pixels and the legs three.
    enum Variant { case standard, small, tiny }

    /// The geometry table. Values are grid units on a 24 × 24 canvas.
    struct Geometry {
        let apexX: CGFloat = 12        // axis of symmetry
        let top: CGFloat = 2           // y of the apex point
        let base: CGFloat = 21         // y of the baseline
        let halfWidth: CGFloat = 10.6  // half the width at the baseline
        let gapTop: CGFloat            // the lift: the horizontal cut between apex and legs
        let gapBottom: CGFloat
        let legWidth: CGFloat          // horizontal thickness of each leg
        let rApex: CGFloat = 1.9       // corner radii
        let rBase: CGFloat = 1.3
        let rNotch: CGFloat
        let rCut: CGFloat              // the four corners that meet the cut
        let rInnerBase: CGFloat = 0.5
        static let standard = Geometry(gapTop: 8.2, gapBottom: 10.4, legWidth: 5.5, rNotch: 0.8, rCut: 0.3)
        static let small = Geometry(gapTop: 7.6, gapBottom: 10.8, legWidth: 6.0, rNotch: 1.0, rCut: 0)
        static let tiny = Geometry(gapTop: 6.8, gapBottom: 11.4, legWidth: 7.0, rNotch: 1.2, rCut: 0)
    }

    static func geometry(_ v: Variant) -> Geometry {
        switch v { case .standard: return .standard; case .small: return .small; case .tiny: return .tiny }
    }

    /// The mark's bounding box on the 24-grid (the gap is inside it).
    static func bounds(_ v: Variant = .standard) -> CGRect {
        let g = geometry(v)
        return CGRect(x: g.apexX - g.halfWidth, y: g.top, width: 2 * g.halfWidth, height: g.base - g.top)
    }

    /// Both pieces (apex, then legs with the crossbar) as grid-unit polygons with per-vertex fillet radii.
    static func polygons(_ v: Variant = .standard) -> [(points: [CGPoint], radii: [CGFloat])] {
        let g = geometry(v)
        let k = g.halfWidth / (g.base - g.top)          // horizontal run per unit of drop
        func hw(_ y: CGFloat) -> CGFloat { (y - g.top) * k }
        let notchY = g.top + g.legWidth / k            // where the inner edges of the legs meet
        let apex: [CGPoint] = [CGPoint(x: g.apexX, y: g.top), CGPoint(x: g.apexX + hw(g.gapTop), y: g.gapTop), CGPoint(x: g.apexX - hw(g.gapTop), y: g.gapTop)]
        let body: [CGPoint] = [
            CGPoint(x: g.apexX - hw(g.gapBottom), y: g.gapBottom), CGPoint(x: g.apexX + hw(g.gapBottom), y: g.gapBottom),
            CGPoint(x: g.apexX + g.halfWidth, y: g.base), CGPoint(x: g.apexX + g.halfWidth - g.legWidth, y: g.base),
            CGPoint(x: g.apexX, y: notchY),
            CGPoint(x: g.apexX - g.halfWidth + g.legWidth, y: g.base), CGPoint(x: g.apexX - g.halfWidth, y: g.base),
        ]
        return [(apex, [g.rApex, g.rCut, g.rCut]), (body, [g.rCut, g.rCut, g.rBase, g.rInnerBase, g.rNotch, g.rInnerBase, g.rBase])]
    }

    /// The mark as one path, scaled so the 24-unit grid fills `rect` (y down, as in SwiftUI and SVG).
    /// Pass `flipped: true` for an AppKit context whose y axis points up.
    static func path(in rect: CGRect, variant: Variant = .standard, flipped: Bool = false) -> CGPath {
        let scale = min(rect.width, rect.height) / 24
        var t = CGAffineTransform(translationX: rect.minX + (rect.width - 24 * scale) / 2, y: rect.minY + (rect.height - 24 * scale) / 2)
        if flipped { t = t.translatedBy(x: 0, y: 24 * scale).scaledBy(x: scale, y: -scale) } else { t = t.scaledBy(x: scale, y: scale) }
        let path = CGMutablePath()
        for poly in polygons(variant) {
            let n = poly.points.count
            let start = midpoint(poly.points[n - 1], poly.points[0])
            path.move(to: start, transform: t)
            for i in 0..<n {
                let p = poly.points[i], next = poly.points[(i + 1) % n], r = poly.radii[i]
                if r > 0 { path.addArc(tangent1End: p, tangent2End: next, radius: r, transform: t) } else { path.addLine(to: p, transform: t) }
            }
            path.closeSubpath()
        }
        return path
    }

    /// The outline variant: the same shapes stroked (Blueprint icon). `lineWidth` is in grid units.
    static func outline(in rect: CGRect, lineWidth: CGFloat, variant: Variant = .standard, flipped: Bool = false) -> CGPath {
        let scale = min(rect.width, rect.height) / 24
        return path(in: rect, variant: variant, flipped: flipped).copy(strokingWithWidth: lineWidth * scale, lineCap: .round, lineJoin: .round, miterLimit: 10)
    }

    private static func midpoint(_ a: CGPoint, _ b: CGPoint) -> CGPoint { CGPoint(x: (a.x + b.x) / 2, y: (a.y + b.y) / 2) }
}

/// The wordmark (brand/README.md, system.md §4.2): a hand-drawn geometric monoline "airship" on an
/// 18.3-unit-tall canvas (x-height 10, ascender 14, descender 4, baseline y = 14.3), stroke 2.5 with flat
/// terminals and round joins, plus two square i-dots floating 1.7 units above the x-height. The path data is
/// `brand/wordmark.svg` verbatim, so the app and the brand files render the same letters; no font is involved.
enum BrandWordmark {
    static let size = CGSize(width: 60.985, height: 18.3)
    static let strokeWidth: CGFloat = 2.5
    static let baseline: CGFloat = 14.3
    /// The stroked letters: absolute M / L / A commands only.
    static let strokes = "M8.75 9.3A3.75 3.75 0 0 0 1.25 9.3A3.75 3.75 0 0 0 8.75 9.3M8.75 14.3L8.75 4.3M13.45 14.3L13.45 4.3M18.15 14.3L18.15 4.3M18.15 8.95A3.4 3.4 0 0 1 23.5 6.165M30.838 6.682A2 2 0 1 0 28.935 9.3M28.935 9.3A2 2 0 1 1 27.033 11.918M35.335 14.3L35.335 0.3M35.335 9.3A3.75 3.75 0 0 1 42.835 9.3M42.835 9.3L42.835 14.3M47.535 14.3L47.535 4.3M52.235 18.3L52.235 4.3M59.735 9.3A3.75 3.75 0 0 0 52.235 9.3A3.75 3.75 0 0 0 59.735 9.3"
    /// The i-dots: 2.5-unit squares, radius 0.5.
    static let dots: [CGRect] = [CGRect(x: 12.2, y: 0.1, width: 2.5, height: 2.5), CGRect(x: 46.285, y: 0.1, width: 2.5, height: 2.5)]

    /// Points per wordmark unit when the wordmark is `height` tall.
    static func scale(forHeight height: CGFloat) -> CGFloat { height / size.height }

    /// The letters' centre lines scaled to `scale` points per unit, origin at `origin` (y down). Stroke them
    /// with `strokeWidth * scale`, butt caps, round joins.
    static func strokePath(scale: CGFloat, origin: CGPoint = .zero) -> CGPath {
        let t = CGAffineTransform(translationX: origin.x, y: origin.y).scaledBy(x: scale, y: scale)
        let path = CGMutablePath()
        var current = CGPoint.zero
        for (command, numbers) in commands(strokes) {
            switch command {
            case "M": current = CGPoint(x: numbers[0], y: numbers[1]); path.move(to: current, transform: t)
            case "L": current = CGPoint(x: numbers[0], y: numbers[1]); path.addLine(to: current, transform: t)
            case "A":
                let end = CGPoint(x: numbers[5], y: numbers[6])
                addArc(path, from: current, to: end, rx: numbers[0], ry: numbers[1], large: numbers[3] != 0, sweep: numbers[4] != 0, transform: t)
                current = end
            default: break
            }
        }
        return path
    }

    /// The i-dots as filled rounded squares, scaled like `strokePath`.
    static func dotPath(scale: CGFloat, origin: CGPoint = .zero) -> CGPath {
        let path = CGMutablePath()
        for r in dots {
            let rect = CGRect(x: origin.x + r.minX * scale, y: origin.y + r.minY * scale, width: r.width * scale, height: r.height * scale)
            path.addRoundedRect(in: rect, cornerWidth: 0.5 * scale, cornerHeight: 0.5 * scale)
        }
        return path
    }

    private static func commands(_ data: String) -> [(Character, [CGFloat])] {
        var out: [(Character, [CGFloat])] = []
        var numbers: [CGFloat] = [], token = ""
        func flush() { if let v = Double(token) { numbers.append(CGFloat(v)) }; token = "" }
        for ch in data {
            if ch.isLetter { flush(); if let last = out.indices.last { out[last].1 = numbers }; numbers = []; out.append((ch, [])) }
            else if ch == " " || ch == "," { flush() }
            else { token.append(ch) }
        }
        flush()
        if let last = out.indices.last { out[last].1 = numbers }
        return out
    }

    /// SVG arc (endpoint form, no rotation) → centre form (SVG implementation notes F.6.5).
    private static func addArc(_ path: CGMutablePath, from p1: CGPoint, to p2: CGPoint, rx: CGFloat, ry: CGFloat, large: Bool, sweep: Bool, transform t: CGAffineTransform) {
        var rx = abs(rx), ry = abs(ry)
        guard rx > 0, ry > 0, p1 != p2 else { path.addLine(to: p2, transform: t); return }
        let x1 = (p1.x - p2.x) / 2, y1 = (p1.y - p2.y) / 2
        let lambda = (x1 * x1) / (rx * rx) + (y1 * y1) / (ry * ry)
        if lambda > 1 { rx *= lambda.squareRoot(); ry *= lambda.squareRoot() }
        let sign: CGFloat = large != sweep ? 1 : -1
        let num = rx * rx * ry * ry - rx * rx * y1 * y1 - ry * ry * x1 * x1
        let den = rx * rx * y1 * y1 + ry * ry * x1 * x1
        let coef = sign * (max(0, num / den)).squareRoot()
        let cx1 = coef * rx * y1 / ry, cy1 = coef * -ry * x1 / rx
        let center = CGPoint(x: cx1 + (p1.x + p2.x) / 2, y: cy1 + (p1.y + p2.y) / 2)
        func angle(_ ux: CGFloat, _ uy: CGFloat, _ vx: CGFloat, _ vy: CGFloat) -> CGFloat {
            let dot = ux * vx + uy * vy, len = ((ux * ux + uy * uy) * (vx * vx + vy * vy)).squareRoot()
            let a = acos(max(-1, min(1, dot / len)))
            return (ux * vy - uy * vx) < 0 ? -a : a
        }
        let theta1 = angle(1, 0, (x1 - cx1) / rx, (y1 - cy1) / ry)
        var delta = angle((x1 - cx1) / rx, (y1 - cy1) / ry, (-x1 - cx1) / rx, (-y1 - cy1) / ry)
        if !sweep, delta > 0 { delta -= 2 * .pi } else if sweep, delta < 0 { delta += 2 * .pi }
        // Circular in practice (rx == ry); the ellipse case scales a unit arc. Added straight into `path` (the
        // current point is the arc's start, so no line is inserted): `addPath` would merge the arc's leading
        // move with the previous one and drop the transform.
        let unit = CGAffineTransform(translationX: center.x, y: center.y).scaledBy(x: rx, y: ry)
        path.addArc(center: .zero, radius: 1, startAngle: theta1, endAngle: theta1 + delta, clockwise: delta < 0, transform: unit.concatenating(t))
    }
}

#if canImport(SwiftUI)
/// The mark as a SwiftUI `Shape`; fill it with `P.text` in app chrome. Sizes at or under 16 pt use the `small`
/// variant. `tight` fits the mark's own bounds (21.2 × 19 grid units) to the rect instead of the 24-unit canvas,
/// which the lockups use to place the mark on the wordmark's baseline (system.md §4.2).
struct BrandMarkShape: Shape {
    var variant: BrandMark.Variant? = nil
    var tight = false
    func path(in rect: CGRect) -> Path {
        let v = variant ?? (min(rect.width, rect.height) <= 16 ? .small : .standard)
        guard tight else { return Path(BrandMark.path(in: rect, variant: v)) }
        let b = BrandMark.bounds(v)
        let scale = min(rect.width / b.width, rect.height / b.height)
        let canvas = CGRect(x: rect.midX - (b.midX) * scale, y: rect.midY - b.midY * scale, width: 24 * scale, height: 24 * scale)
        return Path(BrandMark.path(in: canvas, variant: v))
    }
}

/// The wordmark's letters as a `Shape` to stroke (`BrandWordmark.strokeWidth` × the scale) and its i-dots as a
/// `Shape` to fill; `BrandWordmarkView` composes both at a height.
struct BrandWordmarkStrokes: Shape {
    func path(in rect: CGRect) -> Path {
        let scale = min(rect.width / BrandWordmark.size.width, rect.height / BrandWordmark.size.height)
        return Path(BrandWordmark.strokePath(scale: scale, origin: rect.origin))
    }
}
struct BrandWordmarkDots: Shape {
    func path(in rect: CGRect) -> Path {
        let scale = min(rect.width / BrandWordmark.size.width, rect.height / BrandWordmark.size.height)
        return Path(BrandWordmark.dotPath(scale: scale, origin: rect.origin))
    }
}
#endif
