import SwiftUI

struct PanelMarkView: View {
    var size: CGFloat = 16
    var color: Color = P.text
    var body: some View {
        BrandMarkShape(variant: size <= 16 ? .small : .standard).fill(color)
            .frame(width: size, height: size)
            .accessibilityLabel("Airship")
    }
}

struct BrandWordmarkView: View {
    var height: CGFloat
    var color: Color = P.text
    var body: some View {
        let scale = BrandWordmark.scale(forHeight: height)
        BrandWordmarkShape().fill(color)
        .frame(width: BrandWordmark.size.width * scale, height: height)
    }
}

struct BrandLockup: View {
    var unit: CGFloat = 1
    var stacked = false
    var color: Color = P.text

    private var markBounds: CGRect { BrandMark.bounds(.standard) }

    var body: some View {
        Group {
            if stacked {
                let markH = 26 * unit, markW = markH * markBounds.width / markBounds.height
                VStack(spacing: 7 * unit) {
                    BrandMarkShape(tight: true).fill(color).frame(width: markW, height: markH)
                    BrandWordmarkView(height: BrandWordmark.size.height * unit, color: color)
                }
            } else {
                let markH = 16 * unit, markW = markH * markBounds.width / markBounds.height
                HStack(alignment: .center, spacing: 5.2 * unit) {
                    BrandMarkShape(tight: true).fill(color).frame(width: markW, height: markH)
                    BrandWordmarkView(height: BrandWordmark.size.height * unit, color: color)
                }
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Airship")
    }
}

