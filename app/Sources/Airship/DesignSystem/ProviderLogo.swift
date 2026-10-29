import SwiftUI
import AppKit

/// Official monochrome vendor marks; custom providers use a neutral model glyph.
struct ProviderLogo: View {
    let brand: String?
    var body: some View {
        Group {
            if let brand, let image = Self.images[brand] {
                Image(nsImage: image).renderingMode(.template).resizable().scaledToFit()
            } else {
                Image(systemName: "cpu").resizable().scaledToFit()
            }
        }
        .frame(width: Space.scaled(14), height: Space.scaled(14))
        .foregroundStyle(P.text2)
        .accessibilityHidden(true)
    }
    private static let images: [String: NSImage] = {
        var result: [String: NSImage] = [:]
        for brand in ["openai", "anthropic"] {
            if let url = Bundle.module.url(forResource: brand, withExtension: "pdf", subdirectory: "ProviderLogos"),
               let image = NSImage(contentsOf: url) { result[brand] = image }
        }
        return result
    }()
}
