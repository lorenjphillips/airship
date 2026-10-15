import SwiftUI

/// The Apex mark in app chrome (system.md §4.2): `BrandMarkShape` from `Icon/Mark.swift`, filled with `P.text`.
/// 24 pt on Setup, where the mark stands alone; the header and About use `BrandLockup`. Nothing else draws the logo.
struct PanelMarkView: View {
    var size: CGFloat = 16
    var color: Color = P.text
    var body: some View {
        BrandMarkShape(variant: size <= 16 ? .small : .standard).fill(color)
            .frame(width: size, height: size)
            .accessibilityLabel("Airship")
    }
}

/// The drawn wordmark (`BrandWordmark`, the paths of `brand/wordmark.svg`) at a height, in one colour.
struct BrandWordmarkView: View {
    var height: CGFloat
    var color: Color = P.text
    var body: some View {
        let scale = BrandWordmark.scale(forHeight: height)
        ZStack {
            BrandWordmarkStrokes().stroke(color, style: StrokeStyle(lineWidth: BrandWordmark.strokeWidth * scale, lineCap: .butt, lineJoin: .round))
            BrandWordmarkDots().fill(color)
        }
        .frame(width: BrandWordmark.size.width * scale, height: height)
    }
}

/// The one lockup component (§4.2, brand/README.md). Horizontal: the mark 16 units tall on the wordmark's
/// baseline, gap 5.2 units; stacked: the mark 26 units tall centred 7 units above the wordmark. `unit` is the
/// size of one lockup unit in points (the wordmark's x-height is 10 units). The header uses `unit: 0.875`
/// (mark 14 pt), About the stacked form at `unit: 1.85` (mark 48 pt).
struct BrandLockup: View {
    var unit: CGFloat = 1
    var stacked = false
    var color: Color = P.text

    private var markBounds: CGRect { BrandMark.bounds(.standard) }   // 21.2 × 19 grid units

    var body: some View {
        Group {
            if stacked {
                let markH = 26 * unit, markW = markH * markBounds.width / markBounds.height
                VStack(spacing: 7 * unit) {
                    BrandMarkShape(tight: true).fill(color).frame(width: markW, height: markH)
                    BrandWordmarkView(height: BrandWordmark.size.height * unit, color: color)
                }
            } else {
                // Mark top sits 1.7 u above the wordmark's canvas; its bottom lands on the baseline (14.3 u).
                let markH = 16 * unit, markW = markH * markBounds.width / markBounds.height
                HStack(alignment: .top, spacing: 5.2 * unit) {
                    BrandMarkShape(tight: true).fill(color).frame(width: markW, height: markH)
                    BrandWordmarkView(height: BrandWordmark.size.height * unit, color: color).padding(.top, 1.7 * unit)
                }
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Airship")
    }
}

/// Mark + wordmark lockup for the main header (§4.2): the horizontal `BrandLockup` with a 14 pt mark.
struct PanelWordmark: View {
    var body: some View { BrandLockup(unit: 0.875) }
}
