import QuartzCore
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

struct WorkingMark: View {
    var height: CGFloat = 11
    var color: Color = P.accent
    var animated = true
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let bounds = BrandMark.bounds(.small)
        Group {
            if !animated || reduceMotion || Motion.reduced {
                BrandMarkShape(variant: .small, tight: true).fill(color)
            } else {
                WorkingMarkLayers(color: NSColor(color))
            }
        }
        .frame(width: height * bounds.width / bounds.height, height: height)
        .accessibilityHidden(true)
    }
}

private struct WorkingMarkLayers: NSViewRepresentable {
    let color: NSColor

    final class Mark: NSView {
        var color: NSColor = .clear { didSet { needsLayout = true } }
        private let modules = (0..<3).map { _ in CAShapeLayer() }

        override init(frame: NSRect) {
            super.init(frame: frame)
            wantsLayer = true
            modules.forEach { layer?.addSublayer($0) }
        }
        required init?(coder: NSCoder) { nil }
        override var isFlipped: Bool { true }

        override func layout() {
            super.layout()
            let mark = BrandMark.bounds(.small)
            let scale = min(bounds.width / mark.width, bounds.height / mark.height)
            let canvas = CGRect(x: bounds.midX - mark.midX * scale, y: bounds.midY - mark.midY * scale, width: 24 * scale, height: 24 * scale)
            effectiveAppearance.performAsCurrentDrawingAppearance {
                for (index, module) in modules.enumerated() {
                    module.frame = bounds
                    module.path = BrandMark.path(in: canvas, variant: .small, module: index)
                    module.fillColor = color.cgColor
                }
            }
        }
        override func viewDidChangeEffectiveAppearance() {
            super.viewDidChangeEffectiveAppearance()
            needsLayout = true
        }
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            guard window != nil else { return }
            for (index, module) in modules.enumerated() where module.animation(forKey: "wave") == nil {
                let wave = CABasicAnimation(keyPath: "opacity")
                wave.fromValue = 1; wave.toValue = 0.25; wave.duration = 0.75
                wave.autoreverses = true; wave.repeatCount = .infinity
                wave.timeOffset = Double(index) * 0.5
                wave.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
                wave.isRemovedOnCompletion = false
                module.add(wave, forKey: "wave")
            }
        }
    }

    func makeNSView(context: Context) -> Mark { let view = Mark(); view.color = color; return view }
    func updateNSView(_ view: Mark, context: Context) { if view.color != color { view.color = color } }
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
