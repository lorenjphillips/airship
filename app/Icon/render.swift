// Renders the app icon and the alternate icons from the Apex mark (docs/design/system.md §4.3–4.4).
// Run from app/:
//   swiftc -O -o .build/render-icon Icon/Mark.swift Icon/render.swift && .build/render-icon
// Writes Resources/Airship.icns and Icon/icon-1024.png (the default tile, "Ink") and, for every variant in
// `tiles`, Resources/AppIcons/<id>.png (1024 px) and Resources/AppIcons/<id>.icns (16–1024 with @2x reps).
// `.build/Airship.iconset` is scratch. No PNG of the mark is ever a source: the geometry lives in Mark.swift.
import AppKit
import Foundation

// MARK: - Variants

struct Tile {
    enum Fill { case flat(UInt32), vertical(UInt32, UInt32), stops([(UInt32, CGFloat)]) }
    enum Mark { case fill(UInt32), outline(UInt32) }
    let id: String
    let name: String
    let fill: Fill
    let mark: Mark
    var innerStroke: (UInt32, CGFloat)? = nil   // colour, alpha: a 1 px inner highlight at the tile edge
    var grid: (UInt32, CGFloat)? = nil          // colour, alpha: Blueprint's 64 px grid
}

extension Tile.Mark {
    /// At 32 px and below an outline turns to mud, so every tile uses the filled small variant there.
    var smallSize: Tile.Mark { if case .outline(let c) = self { return .fill(c) }; return self }
    var colour: UInt32 { switch self { case .fill(let c), .outline(let c): return c } }
}

/// The 16 and 32 px reps are drawn pixel by pixel rather than from the scaled geometry (docs/design/system.md §4.1):
/// a row is `(width, notch)` centred on the axis, `nil` is the lifted cut, and a notch of 0 is a solid row. The
/// apex is a true triangle (1 → 3 → 5 px), the cut is one or two whole pixels, the legs stay 2 or 3 px and the
/// notch opens from the crossbar, so the mark reads as an A rather than a tent with a dash above it.
struct PixelMark {
    let width: Int
    let rows: [(width: Int, notch: Int)?]
    let origin: (x: Int, y: Int)   // top-left pixel of the mark on the icon canvas (y down)
    var height: Int { rows.count }

    /// 16 px: a 12 px tile at (2, 2); the mark is 9 × 9 at (3, 3), one row of air above and two below.
    static let px16 = PixelMark(width: 9, rows: [(1, 0), (3, 0), nil, (5, 0), (5, 1), (7, 3), (7, 3), (9, 5), (9, 5)], origin: (3, 3))
    /// 32 px: a 26 px tile at (3, 3); the mark is 21 × 18 at (5, 6), the cut two rows, the legs three px wide.
    static let px32 = PixelMark(width: 21, rows: [(1, 0), (3, 0), (3, 0), (5, 0), nil, nil, (9, 0), (9, 0), (11, 3), (11, 5), (13, 7), (13, 7), (15, 9), (17, 11), (17, 11), (19, 13), (19, 13), (21, 15)], origin: (5, 6))

    static func forSize(_ pixels: Int) -> PixelMark? { pixels == 16 ? px16 : pixels == 32 ? px32 : nil }

    /// Fills the mark's pixels in `colour` on a y-up context that is already scaled from `pixels` to 1024 canvas units.
    func draw(in cg: CGContext, pixels: Int, colour: NSColor) {
        let unit = 1024 / CGFloat(pixels)
        cg.saveGState()
        cg.setShouldAntialias(false)
        cg.setFillColor(colour.cgColor)
        for (i, row) in rows.enumerated() {
            guard let row else { continue }
            let y = CGFloat(pixels - 1 - (origin.y + i)) * unit
            let left = origin.x + (width - row.width) / 2
            func fill(_ x0: Int, _ count: Int) { cg.fill(CGRect(x: CGFloat(x0) * unit, y: y, width: CGFloat(count) * unit, height: unit)) }
            if row.notch == 0 { fill(left, row.width) }
            else {
                let leg = (row.width - row.notch) / 2
                fill(left, leg); fill(left + leg + row.notch, leg)
            }
        }
        cg.restoreGState()
    }
}

let tiles: [Tile] = [
    Tile(id: "ink", name: "Ink", fill: .vertical(0x1C1C23, 0x0E0E12), mark: .fill(0xF5F5F7), innerStroke: (0xFFFFFF, 0.08)),
    Tile(id: "paper", name: "Paper", fill: .vertical(0xFAFAFA, 0xEFEFF1), mark: .fill(0x17171B), innerStroke: (0x000000, 0.06)),
    // Graphite is the mid-grey tile with the dark mark, so it reads apart from Ink (dark tile, light mark) at every size.
    Tile(id: "graphite", name: "Graphite", fill: .vertical(0x9C9CA5, 0x7A7A83), mark: .fill(0x1B1B20), innerStroke: (0xFFFFFF, 0.12)),
    Tile(id: "indigo", name: "Indigo", fill: .vertical(0x5563E3, 0x3542B3), mark: .fill(0xFFFFFF), innerStroke: (0xFFFFFF, 0.10)),
    Tile(id: "dusk", name: "Dusk", fill: .stops([(0x1B1F3B, 0), (0x2B2A4A, 0.55), (0xC86B4A, 1)]), mark: .fill(0xFFF4E8), innerStroke: (0xFFFFFF, 0.08)),
    Tile(id: "blueprint", name: "Blueprint", fill: .flat(0x2440A7), mark: .outline(0xFFFFFF), innerStroke: (0xFFFFFF, 0.08), grid: (0xFFFFFF, 0.07)),
]

// MARK: - Drawing

func color(_ hex: UInt32, _ alpha: CGFloat = 1) -> NSColor {
    NSColor(srgbRed: CGFloat((hex >> 16) & 255) / 255, green: CGFloat((hex >> 8) & 255) / 255, blue: CGFloat(hex & 255) / 255, alpha: alpha)
}

/// The macOS icon shape: an 824 px continuous-corner square centred on the 1024 canvas (Apple's icon grid).
/// Corners use the three-segment Bézier approximation of a continuous curve, not circular arcs.
func squircle(_ r: CGRect, radius: CGFloat) -> NSBezierPath {
    let p = NSBezierPath()
    let k: [CGFloat] = [1.528665, 1.08849, 0.868407, 0.631494, 0.074911, 0.372824, 0.169060]
    let l = k[0] * radius
    // Corner from a point on edge A (distance l from the corner) to a point on edge B, as 3 cubic segments.
    func corner(_ cx: CGFloat, _ cy: CGFloat, _ ax: CGFloat, _ ay: CGFloat, _ bx: CGFloat, _ by: CGFloat) {
        // (ax, ay) and (bx, by) are unit directions from the corner along edge A and edge B.
        func pt(_ a: CGFloat, _ b: CGFloat) -> CGPoint { CGPoint(x: cx + ax * a * radius + bx * b * radius, y: cy + ay * a * radius + by * b * radius) }
        p.curve(to: pt(k[3], k[4]), controlPoint1: pt(k[1], 0), controlPoint2: pt(k[2], 0))
        p.curve(to: pt(k[4], k[3]), controlPoint1: pt(k[5], k[6]), controlPoint2: pt(k[6], k[5]))
        p.curve(to: pt(0, k[0]), controlPoint1: pt(0, k[2]), controlPoint2: pt(0, k[1]))
    }
    p.move(to: CGPoint(x: r.minX + l, y: r.minY))
    p.line(to: CGPoint(x: r.maxX - l, y: r.minY)); corner(r.maxX, r.minY, -1, 0, 0, 1)
    p.line(to: CGPoint(x: r.maxX, y: r.maxY - l)); corner(r.maxX, r.maxY, 0, -1, -1, 0)
    p.line(to: CGPoint(x: r.minX + l, y: r.maxY)); corner(r.minX, r.maxY, 1, 0, 0, -1)
    p.line(to: CGPoint(x: r.minX, y: r.minY + l)); corner(r.minX, r.minY, 0, 1, 1, 0)
    p.close()
    return p
}

/// Renders one tile at `pixels` × `pixels` (y-up AppKit context; the whole drawing is in 1024-canvas units).
func render(_ tile: Tile, pixels: Int) -> NSBitmapImageRep {
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: pixels, pixelsHigh: pixels, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    let ctx = NSGraphicsContext(bitmapImageRep: rep)!
    NSGraphicsContext.current = ctx
    let cg = ctx.cgContext
    cg.setShouldAntialias(true)
    cg.interpolationQuality = .high
    let scale = CGFloat(pixels) / 1024
    cg.scaleBy(x: scale, y: scale)
    let small = pixels <= 32
    // At 16 and 32 px the tile snaps to whole device pixels so its edges and corners stay crisp.
    let inset: CGFloat = small ? (100 * scale).rounded() / scale : 100
    let tileRect = CGRect(x: inset, y: inset, width: 1024 - 2 * inset, height: 1024 - 2 * inset)
    let shape = squircle(tileRect, radius: small ? tileRect.width * 184.3 / 824 : 184.3)

    // Soft drop shadow under the tile at large sizes (the Dock and Finder expect it in the asset).
    if pixels >= 128 {
        cg.saveGState()
        cg.setShadow(offset: CGSize(width: 0, height: -10), blur: 24, color: color(0x000000, 0.28).cgColor)
        color(0x000000, 0.001).setFill(); shape.fill()
        cg.restoreGState()
    }

    // Tile fill.
    cg.saveGState()
    shape.addClip()
    switch tile.fill {
    case .flat(let c): color(c).setFill(); tileRect.fill()
    case .vertical(let top, let bottom): NSGradient(starting: color(top), ending: color(bottom))!.draw(in: tileRect, angle: -90)
    case .stops(let stops):
        let g = NSGradient(colors: stops.map { color($0.0) }, atLocations: stops.map { $0.1 }, colorSpace: .sRGB)!   // first stop at the top
        g.draw(from: CGPoint(x: tileRect.midX, y: tileRect.maxY), to: CGPoint(x: tileRect.midX, y: tileRect.minY), options: [])
    }
    if let (gc, ga) = tile.grid, !small {
        color(gc, ga).setStroke()
        let line = NSBezierPath(); line.lineWidth = 2
        var x = tileRect.minX + 32; while x < tileRect.maxX { line.move(to: CGPoint(x: x, y: tileRect.minY)); line.line(to: CGPoint(x: x, y: tileRect.maxY)); x += 64 }
        var y = tileRect.minY + 32; while y < tileRect.maxY { line.move(to: CGPoint(x: tileRect.minX, y: y)); line.line(to: CGPoint(x: tileRect.maxX, y: y)); y += 64 }
        line.stroke()
    }
    // Inner highlight: a 1 px (at 1024, 2 px) stroke inside the edge, strongest along the top.
    if let (sc, sa) = tile.innerStroke, !small {
        let inner = squircle(tileRect.insetBy(dx: 1.5, dy: 1.5), radius: 183)
        inner.lineWidth = 3
        let fade = NSGradient(starting: color(sc, sa * 1.6), ending: color(sc, sa * 0.3))!
        cg.saveGState()
        inner.addClip()
        cg.addPath(inner.cgPath); cg.replacePathWithStrokedPath(); cg.clip()
        fade.draw(from: CGPoint(x: tileRect.midX, y: tileRect.maxY), to: CGPoint(x: tileRect.midX, y: tileRect.minY), options: [])
        cg.restoreGState()
    }
    cg.restoreGState()

    // The mark: bottom width 590 px (1 unit = 27.8 px) with a 12 px optical lift. The 16 and 32 px reps are
    // hand-set pixel grids (`PixelMark`); every other size draws the geometry table.
    if let grid = PixelMark.forSize(pixels) {
        grid.draw(in: cg, pixels: pixels, colour: color(tile.mark.smallSize.colour))
        NSGraphicsContext.restoreGraphicsState()
        return rep
    }
    let variant: BrandMark.Variant = small ? .tiny : .standard
    let unit: CGFloat = small ? 30 : 27.8
    let box = CGRect(x: 512 - 12 * unit, y: 512 - 12 * unit + (small ? 8 : 12), width: 24 * unit, height: 24 * unit)
    switch small ? tile.mark.smallSize : tile.mark {
    case .fill(let c):
        let path = BrandMark.path(in: box, variant: variant, flipped: true)
        if !small {
            cg.saveGState()
            cg.setShadow(offset: CGSize(width: 0, height: -6), blur: 14, color: color(0x000000, tile.id == "paper" ? 0.10 : 0.22).cgColor)
            cg.addPath(path); cg.setFillColor(color(c).cgColor); cg.fillPath()
            cg.restoreGState()
        }
        cg.addPath(path); cg.setFillColor(color(c).cgColor); cg.fillPath()
    case .outline(let c):
        cg.addPath(BrandMark.outline(in: box, lineWidth: 1.5, variant: variant, flipped: true))   // 1.5 units ≈ 42 px
        cg.setFillColor(color(c).cgColor); cg.fillPath()
    }
    NSGraphicsContext.restoreGraphicsState()
    return rep
}

extension NSBezierPath {
    var cgPath: CGPath {
        let path = CGMutablePath(); var pts = [CGPoint](repeating: .zero, count: 3)
        for i in 0..<elementCount {
            switch element(at: i, associatedPoints: &pts) {
            case .moveTo: path.move(to: pts[0])
            case .lineTo: path.addLine(to: pts[0])
            case .curveTo, .cubicCurveTo: path.addCurve(to: pts[2], control1: pts[0], control2: pts[1])
            case .quadraticCurveTo: path.addQuadCurve(to: pts[1], control: pts[0])
            case .closePath: path.closeSubpath()
            @unknown default: break
            }
        }
        return path
    }
}

// MARK: - Files

@main enum Render {
    static let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
    static let fm = FileManager.default
    static let iconset = root.appendingPathComponent(".build/Airship.iconset")

    static func png(_ rep: NSBitmapImageRep) -> Data { rep.representation(using: .png, properties: [:])! }

    /// Pixel-doubles a rep `factor` times with no interpolation, for inspecting the small reps.
    static func magnified(_ rep: NSBitmapImageRep, by factor: Int) -> NSBitmapImageRep {
        let w = rep.pixelsWide * factor, h = rep.pixelsHigh * factor
        let out = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: h, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.saveGraphicsState()
        let ctx = NSGraphicsContext(bitmapImageRep: out)!
        NSGraphicsContext.current = ctx
        ctx.cgContext.interpolationQuality = .none
        ctx.cgContext.setShouldAntialias(false)
        if let cgImage = rep.cgImage { ctx.cgContext.draw(cgImage, in: CGRect(x: 0, y: 0, width: w, height: h)) }
        NSGraphicsContext.restoreGraphicsState()
        return out
    }

    static func writeIcns(_ tile: Tile, to icns: URL) throws {
        try? fm.removeItem(at: iconset)
        try fm.createDirectory(at: iconset, withIntermediateDirectories: true)
        for size in [16, 32, 128, 256, 512] {
            for factor in [1, 2] {
                let name = "icon_\(size)x\(size)\(factor == 2 ? "@2x" : "").png"
                try png(render(tile, pixels: size * factor)).write(to: iconset.appendingPathComponent(name))
            }
        }
        let p = Process(); p.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
        p.arguments = ["-c", "icns", iconset.path, "-o", icns.path]
        try p.run(); p.waitUntilExit()
        if p.terminationStatus != 0 { fputs("iconutil failed for \(tile.id)\n", stderr); exit(p.terminationStatus) }
    }

    static func main() throws {
        let appIcons = root.appendingPathComponent("Resources/AppIcons")
        try fm.createDirectory(at: appIcons, withIntermediateDirectories: true)
        for tile in tiles {
            try png(render(tile, pixels: 1024)).write(to: appIcons.appendingPathComponent("\(tile.id).png"))
            try writeIcns(tile, to: appIcons.appendingPathComponent("\(tile.id).icns"))
            print("rendered \(tile.id)")
        }
        let ink = tiles[0]
        try png(render(ink, pixels: 1024)).write(to: root.appendingPathComponent("Icon/icon-1024.png"))
        try writeIcns(ink, to: root.appendingPathComponent("Resources/Airship.icns"))
        try? fm.removeItem(at: iconset)
        // The 16 and 32 px reps of every tile at 8×, nearest-neighbour, to check the pixel grids by eye (`.build/`, never shipped).
        for tile in tiles { for size in [16, 32] { try png(magnified(render(tile, pixels: size), by: 8)).write(to: root.appendingPathComponent(".build/icon-\(tile.id)-\(size)@8x.png")) } }
        for size in [16, 32] { try png(magnified(render(ink, pixels: size), by: 8)).write(to: root.appendingPathComponent(".build/icon-\(size)@8x.png")) }
        print("wrote Resources/Airship.icns, Icon/icon-1024.png and .build/icon-*@8x.png")
    }
}
