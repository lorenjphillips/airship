import AppKit
import PDFKit

@main struct ViewerPDFHarness {
    @MainActor static func main() async throws {
        let output = URL(fileURLWithPath: CommandLine.arguments[1])
        try FileManager.default.createDirectory(at: output, withIntermediateDirectories: true)
        let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 960, pixelsHigh: 540, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
        NSColor.blue.setFill(); NSRect(x: 0, y: 0, width: 960, height: 540).fill()
        NSGraphicsContext.restoreGraphicsState()
        let document = PDFDocument()
        document.insert(PDFPage(image: NSImage(cgImage: bitmap.cgImage!, size: .zero))!, at: 0)
        let data = document.dataRepresentation()!
        let file = output.appendingPathComponent("fixture.pdf")
        try data.write(to: file)
        let page = try await LocalFileProvider().read(ViewerLocation(host: "fixture", path: file.path, local: true), offset: 0).get()
        precondition(page.kind == .pdf && page.pdf != nil, "provider must prepare a PDF off-main")
        let restored = page.pdf!.document()!
        let thumbnail = restored.page(at: 0)!.thumbnail(of: NSSize(width: 500, height: 300), for: .mediaBox)
        let result = NSBitmapImageRep(data: thumbnail.tiffRepresentation!)!
        try result.representation(using: .png, properties: [:])!.write(to: output.appendingPathComponent("pdf-fixture-check.png"))
        let color = result.colorAt(x: result.pixelsWide / 2, y: result.pixelsHigh / 2)!.usingColorSpace(.deviceRGB)!
        let oversized = output.appendingPathComponent("large.pdf")
        try (data + Data(repeating: 0, count: LocalFileProvider.mediaLimit)).write(to: oversized)
        let fallback = try await LocalFileProvider().read(ViewerLocation(host: "fixture", path: oversized.path, local: true), offset: 0).get()
        precondition(fallback.kind == .pdf && fallback.pdf == nil && fallback.data.isEmpty, "oversized PDF must use metadata fallback")
        print("Viewer PDF: background preparation, visible page content and oversized fallback passed")
        precondition(color.blueComponent > 0.7 && color.redComponent < 0.3, "serialized PDF lost its image")
    }
}
