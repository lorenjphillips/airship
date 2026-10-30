// The airship mark, "Formation": three identical chevrons in a balanced triad (brand/README.md,
// docs/design/system.md §4). One geometry table drives everything that draws it: the icon renderer
// (`Icon/render.swift`, compiled together with this file), the app header and About screen (this file is
// symlinked into `Sources/Airship/DesignSystem/BrandMark.swift`), and the generated SVGs under `brand/` (Icon/export.swift).
// Coordinates are a 24-unit grid, origin top-left, y down. Never redraw the mark from a PNG.
import CoreGraphics
import Foundation
#if canImport(SwiftUI)
import SwiftUI
#endif

enum BrandMark {
    /// One geometry, with stronger small-size strokes and no tiny corner fillets.
    enum Variant { case standard, small, tiny }

    /// Formation: three identical 45-degree chevrons whose centers form an equilateral triangle.
    /// Values are grid units on a 24 × 24 canvas. Every surface exports this same table.
    struct Geometry {
        let moduleWidth: CGFloat = 8
        let rise: CGFloat = 4
        let thickness: CGFloat
        let horizontalStep: CGFloat = 5.2
        let top: CGFloat = 2.7
        let radius: CGFloat
        var rowDrop: CGFloat { horizontalStep * sqrt(3) }
        var origins: [CGPoint] {
            [CGPoint(x: 8, y: top),
             CGPoint(x: 8 - horizontalStep, y: top + rowDrop),
             CGPoint(x: 8 + horizontalStep, y: top + rowDrop)]
        }
        static let standard = Geometry(thickness: 3.2, radius: 0.16)
        static let small = Geometry(thickness: 3.6, radius: 0)
        static let tiny = Geometry(thickness: 3.8, radius: 0)
    }

    static func geometry(_ v: Variant) -> Geometry {
        switch v { case .standard: return .standard; case .small: return .small; case .tiny: return .tiny }
    }

    static func bounds(_ v: Variant = .standard) -> CGRect {
        let g = geometry(v)
        return CGRect(x: 8 - g.horizontalStep, y: g.top,
                      width: g.moduleWidth + 2 * g.horizontalStep,
                      height: g.rowDrop + g.rise + g.thickness)
    }

    /// Leader, lower-left, lower-right. Translation is the only difference between modules.
    static func polygons(_ v: Variant = .standard) -> [(points: [CGPoint], radii: [CGFloat])] {
        let g = geometry(v)
        let module = [CGPoint(x: 0, y: g.rise), CGPoint(x: g.moduleWidth / 2, y: 0),
                      CGPoint(x: g.moduleWidth, y: g.rise), CGPoint(x: g.moduleWidth, y: g.rise + g.thickness),
                      CGPoint(x: g.moduleWidth / 2, y: g.thickness), CGPoint(x: 0, y: g.rise + g.thickness)]
        return g.origins.map { origin in
            (module.map { CGPoint(x: $0.x + origin.x, y: $0.y + origin.y) },
             Array(repeating: g.radius, count: module.count))
        }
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

/// Manrope SemiBold with -0.015 em tracking and custom 45-degree i-dot cuts, converted to filled outlines.
/// Regenerate from Icon/Fonts/manrope-latin-variable.woff2 with Icon/generate-wordmark.sh.
/// No font loading or raster image is required by any logo surface.
enum BrandWordmark {
    static let size = CGSize(width: 57.61670, height: 18.3)
    static let baseline: CGFloat = 13.77216
    static let outline = "M3.44304 14.05515Q2.31108 14.05515 1.54701 13.63539Q0.78294 13.21562 0.39147 12.52229Q0 11.82897 0 10.99887Q0 10.22536 0.27356 9.64052Q0.54711 9.05567 1.08479 8.64534Q1.62247 8.235 2.40541 7.98031Q3.08459 7.78222 3.94299 7.63129Q4.80139 7.48036 5.74941 7.3483Q6.69742 7.21624 7.63129 7.08418L6.91438 7.48036Q6.93325 6.28237 6.40972 5.70224Q5.88619 5.12211 4.61273 5.12211Q3.81093 5.12211 3.14119 5.49472Q2.47144 5.86732 2.20732 6.72572L0.36789 6.15974Q0.74521 4.84856 1.80642 4.07505Q2.86763 3.30155 4.6316 3.30155Q5.99938 3.30155 7.01343 3.76848Q8.02747 4.23541 8.49912 5.24474Q8.74438 5.74469 8.80098 6.30124Q8.85758 6.85778 8.85758 7.49923L8.85758 13.77216L7.11247 13.77216L7.11247 11.44222L7.45206 11.74407Q6.82005 12.91376 5.84374 13.48446Q4.86742 14.05515 3.44304 14.05515ZM3.79206 12.44211Q4.6316 12.44211 5.23531 12.14497Q5.83902 11.84784 6.20691 11.38562Q6.57479 10.9234 6.68799 10.42345Q6.84835 9.97067 6.87193 9.40469Q6.89552 8.83871 6.89552 8.49912L7.53696 8.73495Q6.60309 8.87644 5.83902 8.98964Q5.07495 9.10284 4.45709 9.21131Q3.83923 9.31979 3.35814 9.47072Q2.95253 9.61222 2.63652 9.81031Q2.32052 10.0084 2.13657 10.29139Q1.95263 10.57438 1.95263 10.98Q1.95263 11.37619 2.15072 11.71106Q2.34881 12.04593 2.75443 12.24402Q3.16005 12.44211 3.79206 12.44211ZM11.6754 0L12.72774 0L13.18732 0.45958L13.18732 1.9149L11.21582 1.9149L11.21582 0.45958ZM11.21582 13.77216L11.21582 3.58454L13.18732 3.58454L13.18732 13.77216ZM15.73423 13.77216L15.73423 3.58454L17.48876 3.58454L17.48876 6.05598L17.24351 5.73526Q17.43216 5.24474 17.73402 4.83441Q18.03588 4.42407 18.43206 4.15995Q18.81881 3.87696 19.29518 3.72131Q19.77155 3.56567 20.27149 3.53265Q20.77144 3.49964 21.23366 3.58454L21.23366 5.4334Q20.73371 5.30134 20.12528 5.35794Q19.51686 5.41454 19.00747 5.74469Q18.52639 6.05598 18.24812 6.49933Q17.96985 6.94268 17.84722 7.48508Q17.72459 8.02747 17.72459 8.63119L17.72459 13.77216ZM26.26144 14.04572Q24.40314 14.04572 23.23345 13.22505Q22.06376 12.40438 21.79964 10.91397L23.8183 10.60268Q24.00696 11.39505 24.69085 11.85255Q25.37474 12.31005 26.39351 12.31005Q27.31794 12.31005 27.84147 11.93273Q28.365 11.55541 28.365 10.8951Q28.365 10.50835 28.18106 10.26781Q27.99711 10.02727 27.41227 9.81031Q26.82742 9.59335 25.62943 9.27263Q24.31825 8.93304 23.54946 8.54157Q22.78067 8.1501 22.45523 7.62657Q22.12979 7.10304 22.12979 6.35784Q22.12979 5.4334 22.62031 4.74479Q23.11082 4.05619 24.00224 3.67887Q24.89366 3.30155 26.09165 3.30155Q27.26134 3.30155 28.17634 3.66943Q29.09134 4.03732 29.65732 4.71178Q30.2233 5.38624 30.33649 6.2918L28.31784 6.65969Q28.21407 5.92392 27.62923 5.49943Q27.04438 5.07495 26.11052 5.03722Q25.21438 4.99948 24.65784 5.33436Q24.10129 5.66923 24.10129 6.25407Q24.10129 6.59366 24.31353 6.82948Q24.52577 7.06531 25.13892 7.28227Q25.75206 7.49923 26.95005 7.80108Q28.23294 8.13124 28.98758 8.53214Q29.74222 8.93304 30.06765 9.48487Q30.39309 10.0367 30.39309 10.81964Q30.39309 12.32892 29.29415 13.18732Q28.19521 14.04572 26.26144 14.04572ZM39.345 13.77216L39.345 8.76325Q39.345 8.16897 39.24595 7.54168Q39.14691 6.91438 38.86863 6.3767Q38.59036 5.83902 38.0857 5.50887Q37.58103 5.17871 36.76979 5.17871Q36.24155 5.17871 35.7699 5.35322Q35.29825 5.52773 34.94451 5.91448Q34.59077 6.30124 34.38796 6.93325Q34.18515 7.56526 34.18515 8.47082L32.95887 8.00861Q32.95887 6.62196 33.47768 5.56075Q33.99649 4.49954 34.96809 3.90526Q35.93969 3.31098 37.31691 3.31098Q38.3734 3.31098 39.09031 3.65057Q39.80722 3.99015 40.25528 4.54198Q40.70335 5.09381 40.93918 5.74469Q41.175 6.39557 41.2599 7.01814Q41.34479 7.64072 41.34479 8.11237L41.34479 13.77216ZM32.18536 13.77216L32.18536 0.18866L33.94933 0.18866L33.94933 7.51809L34.18515 7.51809L34.18515 13.77216ZM44.16262 0L45.21496 0L45.67454 0.45958L45.67454 1.9149L43.70304 1.9149L43.70304 0.45958ZM43.70304 13.77216L43.70304 3.58454L45.67454 3.58454L45.67454 13.77216ZM53.00397 14.05515Q51.54186 14.05515 50.55139 13.34296Q49.56093 12.63077 49.05155 11.41392Q48.54216 10.19706 48.54216 8.66892Q48.54216 7.14077 49.04683 5.92392Q49.55149 4.70706 50.53724 4.0043Q51.52299 3.30155 52.96624 3.30155Q54.40005 3.30155 55.4424 4.0043Q56.48474 4.70706 57.05072 5.9192Q57.6167 7.13134 57.6167 8.66892Q57.6167 10.19706 57.05544 11.41863Q56.49418 12.64021 55.46126 13.34768Q54.42835 14.05515 53.00397 14.05515ZM48.21201 18.3L48.21201 3.58454L49.96655 3.58454L49.96655 10.91397L50.19294 10.91397L50.19294 18.3ZM52.73041 12.27232Q53.67371 12.27232 54.29157 11.79124Q54.90943 11.31015 55.21601 10.4942Q55.52258 9.67825 55.52258 8.66892Q55.52258 7.66902 55.21601 6.85778Q54.90943 6.04655 54.27742 5.56546Q53.64541 5.08438 52.66438 5.08438Q51.73995 5.08438 51.14095 5.53716Q50.54196 5.98995 50.25425 6.80119Q49.96655 7.61242 49.96655 8.66892Q49.96655 9.72541 50.24954 10.53665Q50.53253 11.34789 51.14567 11.8101Q51.75881 12.27232 52.73041 12.27232Z"

    static func scale(forHeight height: CGFloat) -> CGFloat { height / size.height }
    static func path(scale: CGFloat, origin: CGPoint = .zero) -> CGPath {
        let t = CGAffineTransform(translationX: origin.x, y: origin.y).scaledBy(x: scale, y: scale)
        let path = CGMutablePath()
        for (command, n) in commands(outline) {
            func p(_ i: Int) -> CGPoint { CGPoint(x: n[i], y: n[i + 1]) }
            switch command {
            case "M": path.move(to: p(0), transform: t)
            case "L": path.addLine(to: p(0), transform: t)
            case "Q": path.addQuadCurve(to: p(2), control: p(0), transform: t)
            case "C": path.addCurve(to: p(4), control1: p(0), control2: p(2), transform: t)
            case "Z": path.closeSubpath()
            default: break
            }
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
}

#if canImport(SwiftUI)
/// The mark as a SwiftUI `Shape`; fill it with `P.text` in app chrome. Sizes at or under 16 pt use the `small`
/// variant. `tight` fits the mark's own bounds to the rect instead of the 24-unit canvas,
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

/// Filled outlines of the typeset wordmark.
struct BrandWordmarkShape: Shape {
    func path(in rect: CGRect) -> Path {
        let scale = min(rect.width / BrandWordmark.size.width, rect.height / BrandWordmark.size.height)
        return Path(BrandWordmark.path(scale: scale, origin: rect.origin))
    }
}
#endif
