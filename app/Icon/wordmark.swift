import AppKit
import CoreText
let url = URL(fileURLWithPath: CommandLine.arguments[1])
guard let descriptors = CTFontManagerCreateFontDescriptorsFromURL(url as CFURL) as? [CTFontDescriptor], let descriptor = descriptors.first else {
    throw CocoaError(.fileReadCorruptFile)
}
let weighted = CTFontDescriptorCreateCopyWithAttributes(descriptor, [kCTFontVariationAttribute: [NSNumber(value: 0x77676874): NSNumber(value: 600)]] as CFDictionary)
let font = CTFontCreateWithFontDescriptor(weighted, 100, nil)
let line = CTLineCreateWithAttributedString(NSAttributedString(string: "airship", attributes: [.font: font, .kern: -1.5]))
// The two i dots receive matching 45-degree upper-corner cuts.
// Keep the original font metrics and every other letter contour unchanged.
var iCharacter: UniChar = 105
var iGlyph: CGGlyph = 0
CTFontGetGlyphsForCharacters(font, &iCharacter, &iGlyph, 1)
func outline(_ glyph: CGGlyph) -> CGPath? {
    guard let original = CTFontCreatePathForGlyph(font, glyph, nil) else { return nil }
    guard glyph == iGlyph else { return original }
    let result = CGMutablePath()
    var contour = CGMutablePath()
    original.applyWithBlock { pointer in
        let e = pointer.pointee
        switch e.type {
        case .moveToPoint: contour = CGMutablePath(); contour.move(to: e.points[0])
        case .addLineToPoint: contour.addLine(to: e.points[0])
        case .addQuadCurveToPoint: contour.addQuadCurve(to: e.points[1], control: e.points[0])
        case .addCurveToPoint: contour.addCurve(to: e.points[2], control1: e.points[0], control2: e.points[1])
        case .closeSubpath:
            contour.closeSubpath()
            let b = contour.boundingBoxOfPath
            if b.minY > CTFontGetXHeight(font) {
                let cut = min(b.width, b.height) * 0.24
                let dot = CGMutablePath()
                dot.move(to: CGPoint(x: b.minX + cut, y: b.maxY))
                dot.addLine(to: CGPoint(x: b.maxX - cut, y: b.maxY))
                dot.addLine(to: CGPoint(x: b.maxX, y: b.maxY - cut))
                dot.addLine(to: CGPoint(x: b.maxX, y: b.minY))
                dot.addLine(to: CGPoint(x: b.minX, y: b.minY))
                dot.addLine(to: CGPoint(x: b.minX, y: b.maxY - cut))
                dot.closeSubpath(); result.addPath(dot)
            } else { result.addPath(contour) }
        @unknown default: break
        }
    }
    return result
}
let path = CGMutablePath()
for run in CTLineGetGlyphRuns(line) as! [CTRun] {
    let n = CTRunGetGlyphCount(run)
    var glyphs = [CGGlyph](repeating: 0, count:n), positions = [CGPoint](repeating:.zero,count:n)
    CTRunGetGlyphs(run, CFRange(location:0,length:0), &glyphs)
    CTRunGetPositions(run, CFRange(location:0,length:0), &positions)
    for i in 0..<n { if let glyph = outline(glyphs[i]) {
        path.addPath(glyph,transform:CGAffineTransform(translationX:positions[i].x,y:positions[i].y))
    } }
}
let b=path.boundingBoxOfPath, scale: CGFloat = 18.3 / b.height
var transform=CGAffineTransform(a:scale,b:0,c:0,d:-scale,tx:-b.minX*scale,ty:b.maxY*scale)
let normalized=path.copy(using:&transform)!
func num(_ x:CGFloat)->String { String(format:"%.5f",Double(x)).replacingOccurrences(of:#"\.?0+$"#,with:"",options:.regularExpression) }
var d=""
normalized.applyWithBlock { ptr in
 let e=ptr.pointee
 func p(_ i:Int)->String { "\(num(e.points[i].x)) \(num(e.points[i].y))" }
 switch e.type {
 case .moveToPoint: d += "M\(p(0))"
 case .addLineToPoint: d += "L\(p(0))"
 case .addQuadCurveToPoint: d += "Q\(p(0)) \(p(1))"
 case .addCurveToPoint: d += "C\(p(0)) \(p(1)) \(p(2))"
 case .closeSubpath: d += "Z"
 @unknown default: break
 }
}
let object:[String:Any] = ["width":Double(b.width*scale),"height":18.3,"baseline":Double(b.maxY*scale),"outline":d]
let json=try JSONSerialization.data(withJSONObject:object,options:[.prettyPrinted,.sortedKeys])
try json.write(to:URL(fileURLWithPath:CommandLine.arguments[2]))

if CommandLine.arguments.count > 3 {
    let mark = URL(fileURLWithPath: CommandLine.arguments[3])
    var source = try String(contentsOf: mark, encoding: .utf8)
    let replacements = [
        (#"static let size = CGSize\(width: [\d.]+, height: 18.3\)"#, "static let size = CGSize(width: " + String(format: "%.5f", Double(b.width * scale)) + ", height: 18.3)"),
        (#"static let baseline: CGFloat = [\d.]+"#, "static let baseline: CGFloat = " + String(format: "%.5f", Double(b.maxY * scale))),
        (#"static let outline = \"[^\"]*\""#, "static let outline = \"" + d + "\"")
    ]
    for (pattern, replacement) in replacements {
        let regex = try NSRegularExpression(pattern: pattern)
        source = regex.stringByReplacingMatches(in: source, range: NSRange(source.startIndex..., in: source), withTemplate: NSRegularExpression.escapedTemplate(for: replacement))
    }
    try source.write(to: mark, atomically: true, encoding: .utf8)
}
