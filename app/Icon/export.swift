// Export the canonical Formation geometry to font-independent web and marketing assets.
// swiftc -O Icon/Mark.swift Icon/export.swift -o /tmp/airship-brand && /tmp/airship-brand brand/
import AppKit
import CoreGraphics
import CoreText
import Foundation

@main enum ExportBrand {
    static let ink = "#17171B", paper = "#F5F5F7"
    static func number(_ x: CGFloat) -> String {
        let s = String(format: "%.5f", Double(x))
        return s.replacingOccurrences(of: #"\.?0+$"#, with: "", options: .regularExpression)
    }
    static func data(_ path: CGPath) -> String {
        var out = ""
        path.applyWithBlock { pointer in
            let e = pointer.pointee
            func p(_ i: Int) -> String { "\(number(e.points[i].x)) \(number(e.points[i].y))" }
            switch e.type {
            case .moveToPoint: out += "M\(p(0))"
            case .addLineToPoint: out += "L\(p(0))"
            case .addQuadCurveToPoint: out += "Q\(p(0)) \(p(1))"
            case .addCurveToPoint: out += "C\(p(0)) \(p(1)) \(p(2))"
            case .closeSubpath: out += "Z"
            @unknown default: break
            }
        }
        return out
    }
    static func paths(_ variant: BrandMark.Variant = .standard, color: String = ink) -> String {
        let d = data(BrandMark.path(in: CGRect(x: 0, y: 0, width: 24, height: 24), variant: variant))
        let pieces = d.split(separator: "M").map { "M" + $0 }
        return zip(["leader", "left", "right"], pieces).map { "<path id=\"\($0.0)\" d=\"\($0.1)\" fill=\"\(color)\"/>" }.joined()
    }
    static func word(_ color: String) -> String {
        "<path d=\"\(BrandWordmark.strokes)\" fill=\"none\" stroke=\"\(color)\" stroke-width=\"2.5\" stroke-linecap=\"butt\" stroke-linejoin=\"round\"/>" +
        BrandWordmark.dots.map { "<rect x=\"\(number($0.minX))\" y=\"\(number($0.minY))\" width=\"2.5\" height=\"2.5\" rx=\"0.5\" fill=\"\(color)\"/>" }.joined()
    }
    static func svg(_ body: String, box: String, label: String = "airship") -> String {
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"\(box)\" role=\"img\" aria-label=\"\(label)\">\(body)</svg>\n"
    }
    static func lockup(_ color: String, stacked: Bool = false) -> String {
        let b = BrandMark.bounds(), h: CGFloat = stacked ? 26 : 16, s = h / b.height, w = b.width * s
        let ww = BrandWordmark.size.width
        if stacked {
            let x = (ww - w) / 2
            return svg("<g transform=\"translate(\(number(x - b.minX*s)) \(number(-b.minY*s))) scale(\(number(s)))\">\(paths(color: color))</g><g transform=\"translate(0 33)\">\(word(color))</g>", box: "0 0 \(number(ww)) 51.3")
        }
        return svg("<g transform=\"translate(\(number(-b.minX*s)) \(number(-b.minY*s))) scale(\(number(s)))\">\(paths(color: color))</g><g transform=\"translate(\(number(w+5.2)) 1.7)\">\(word(color))</g>", box: "0 0 \(number(w+5.2+ww)) 20")
    }
    static func png(size: Int, height: Int? = nil, background: Bool, markColor: NSColor, draw: (CGContext) -> Void) -> Data {
        let height = height ?? size
        let space = CGColorSpace(name: CGColorSpace.sRGB)!
        let ctx = CGContext(data: nil, width: size, height: height, bitsPerComponent: 8, bytesPerRow: 0,
                            space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
        ctx.translateBy(x: 0, y: CGFloat(height)); ctx.scaleBy(x: 1, y: -1)
        if background {
            ctx.setFillColor(NSColor(srgbRed: 23/255, green: 23/255, blue: 27/255, alpha: 1).cgColor)
            ctx.fill(CGRect(x: 0, y: 0, width: size, height: height))
        }
        ctx.setFillColor(markColor.cgColor); draw(ctx)
        return NSBitmapImageRep(cgImage: ctx.makeImage()!).representation(using: .png, properties: [:])!
    }
    static func main() throws {
        guard CommandLine.arguments.count == 2 else { throw CocoaError(.fileWriteInvalidFileName) }
        let dest = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
        try FileManager.default.createDirectory(at: dest, withIntermediateDirectories: true)
        func write(_ name: String, _ value: String) throws { try value.write(to: dest.appendingPathComponent(name), atomically: true, encoding: .utf8) }
        for (suffix, color) in [("", ink), ("-dark", paper)] {
            try write("mark\(suffix).svg", svg(paths(color: color), box: "0 0 24 24", label: "airship Formation"))
            try write("mark-small\(suffix).svg", svg(paths(.small, color: color), box: "0 0 24 24", label: "airship Formation"))
            try write("wordmark\(suffix).svg", svg(word(color), box: "0 0 60.985 18.3"))
            try write("lockup\(suffix).svg", lockup(color))
            try write("lockup-stacked\(suffix).svg", lockup(color, stacked: true))
        }
        try write("favicon.svg", svg("<rect width=\"64\" height=\"64\" rx=\"14\" fill=\"\(ink)\"/><g transform=\"translate(2 2) scale(2.5)\">\(paths(.small, color: paper))</g>", box: "0 0 64 64", label: "airship Formation"))
        let black = NSColor(srgbRed: 23/255, green: 23/255, blue: 27/255, alpha: 1)
        let white = NSColor(srgbRed: 245/255, green: 245/255, blue: 247/255, alpha: 1)
        for size in [16, 32, 48, 64, 180, 192, 512, 1024] {
            let mark = png(size: size, background: false, markColor: black) { ctx in
                ctx.addPath(BrandMark.path(in: CGRect(x: 0, y: 0, width: size, height: size), variant: size <= 32 ? .small : .standard)); ctx.fillPath()
            }
            if size == 512 { try mark.write(to: dest.appendingPathComponent("mark-512.png")) }
            let icon = png(size: size, background: true, markColor: white) { ctx in
                let pad = CGFloat(size) * 0.035
                ctx.addPath(BrandMark.path(in: CGRect(x: pad, y: pad, width: CGFloat(size)-2*pad, height: CGFloat(size)-2*pad), variant: size <= 32 ? .small : .standard)); ctx.fillPath()
            }
            try icon.write(to: dest.appendingPathComponent("icon-\(size).png"))
            if size == 180 { try icon.write(to: dest.appendingPathComponent("apple-touch-icon.png")) }
        }
        // Social preview: mark, path-drawn wordmark and the approved product sentence.
        let social = "<rect width=\"1200\" height=\"630\" fill=\"\(ink)\"/><g transform=\"translate(450 72) scale(12.5)\">\(paths(color: paper))</g><g transform=\"translate(402 377) scale(6.5)\">\(word(paper))</g><text x=\"600\" y=\"552\" text-anchor=\"middle\" fill=\"#ABABAB\" font-family=\"Helvetica,Arial,sans-serif\" font-size=\"24\">Connect your machines. Unleash your agents.</text>"
        try write("social-card.svg", svg(social, box: "0 0 1200 630", label: "airship: Connect your machines. Unleash your agents."))
        let socialPNG = png(size: 1200, height: 630, background: true, markColor: white) { ctx in
            ctx.addPath(BrandMark.path(in: CGRect(x: 450, y: 72, width: 300, height: 300))); ctx.fillPath()
            ctx.addPath(BrandWordmark.strokePath(scale: 6.5, origin: CGPoint(x: 402, y: 377)))
            ctx.setStrokeColor(white.cgColor); ctx.setLineWidth(2.5 * 6.5); ctx.setLineCap(.butt); ctx.setLineJoin(.round); ctx.strokePath()
            ctx.addPath(BrandWordmark.dotPath(scale: 6.5, origin: CGPoint(x: 402, y: 377))); ctx.fillPath()
            let attributes: [NSAttributedString.Key: Any] = [.font: CTFontCreateWithName("Helvetica" as CFString, 24, nil),
                .foregroundColor: NSColor(srgbRed: 171/255, green: 171/255, blue: 171/255, alpha: 1)]
            let line = CTLineCreateWithAttributedString(NSAttributedString(string: "Connect your machines. Unleash your agents.", attributes: attributes))
            let width = CTLineGetTypographicBounds(line, nil, nil, nil)
            ctx.saveGState(); ctx.translateBy(x: 600, y: 552); ctx.scaleBy(x: 1, y: -1)
            ctx.textPosition = CGPoint(x: -width/2, y: 0); CTLineDraw(line, ctx); ctx.restoreGState()
        }
        try socialPNG.write(to: dest.appendingPathComponent("social-card.png"))
        print("exported Formation SVGs and PNGs")
    }
}
