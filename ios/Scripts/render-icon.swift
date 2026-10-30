import AppKit
import CoreGraphics
import Foundation

// iOS applies its own icon mask. Draw Ink edge to edge, using the canonical Formation paths.
@main
struct MobileIconRenderer {
    static func main() throws {
        guard CommandLine.arguments.count == 2 else { throw CocoaError(.fileWriteInvalidFileName) }
        let size = 1024
        let space = CGColorSpace(name: CGColorSpace.sRGB)!
        let context = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0,
                                space: space, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
        context.translateBy(x: 0, y: CGFloat(size))
        context.scaleBy(x: 1, y: -1)
        let top = CGColor(red: 28 / 255, green: 28 / 255, blue: 35 / 255, alpha: 1)
        let bottom = CGColor(red: 14 / 255, green: 14 / 255, blue: 18 / 255, alpha: 1)
        let gradient = CGGradient(colorsSpace: space, colors: [top, bottom] as CFArray, locations: [0, 1])!
        context.drawLinearGradient(gradient, start: .zero, end: CGPoint(x: 0, y: size), options: [])
        context.setFillColor(CGColor(red: 245 / 255, green: 245 / 255, blue: 247 / 255, alpha: 1))
        context.addPath(BrandMark.path(in: CGRect(x: 128, y: 128, width: 768, height: 768)))
        context.fillPath()
        let bitmap = NSBitmapImageRep(cgImage: context.makeImage()!)
        try bitmap.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
    }
}
