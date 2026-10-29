import SwiftUI
import AppKit
import GhosttyTerminal

// The token layer (docs/design/system.md §2). Every colour, type style, spacing, radius, border,
// shadow and motion value the app uses lives here, with a hand-chosen light and dark value.
// `P` is kept as the namespace so call sites read `P.text`, `P.accent`, `P.border`.

enum P {
    // MARK: Colour (§2.1)

    struct Token: Equatable {
        let name: String
        let light: UInt32
        let dark: UInt32
        var lightAlpha: Double = 1
        var darkAlpha: Double = 1
        init(name: String, light: UInt32, dark: UInt32, lightAlpha: Double = 1, darkAlpha: Double = 1) {
            self.name = name; self.light = light; self.dark = dark; self.lightAlpha = lightAlpha; self.darkAlpha = darkAlpha
        }
        /// Legacy label order from the first palette; kept so older call sites compile.
        init(name: String, dark: UInt32, light: UInt32) { self.init(name: name, light: light, dark: dark) }
    }

    static let tokens: [Token] = [
        // Surfaces, from the canvas up to floating chrome.
        Token(name: "canvas", light: 0xFFFFFF, dark: 0x0E0F12),
        Token(name: "sidebar", light: 0xF7F7F8, dark: 0x14151A),
        Token(name: "surface", light: 0xFFFFFF, dark: 0x18191D),
        Token(name: "inset", light: 0xF1F1F4, dark: 0x1E1F24),
        Token(name: "raised", light: 0xFFFFFF, dark: 0x20212A),
        Token(name: "hover", light: 0xF0F0F3, dark: 0x1C1D22),
        Token(name: "active", light: 0xE6E6EA, dark: 0x24262C),
        Token(name: "border", light: 0xE3E3E8, dark: 0x26282F),
        Token(name: "borderStrong", light: 0xCFCFD6, dark: 0x363A42),
        // The selected segment: lifted clear of the `inset` track in both appearances (≥ 1.5:1 in dark), with its own hairline.
        Token(name: "pill", light: 0xFFFFFF, dark: 0x3A3D47),
        Token(name: "pillBorder", light: 0xE3E3E8, dark: 0x484C56),
        // Text.
        Token(name: "text", light: 0x17171B, dark: 0xEDEEF1),
        Token(name: "text2", light: 0x5E5E68, dark: 0x9EA1AA),
        Token(name: "text3", light: 0x6B6B74, dark: 0x84878F),
        Token(name: "text4", light: 0xB0B0B8, dark: 0x4C4F58),
        // The one accent.
        Token(name: "accent", light: 0x4A58D8, dark: 0x7C88F4),
        Token(name: "accentHover", light: 0x3F4CC7, dark: 0x8F99F7),
        Token(name: "accentActive", light: 0x3542B3, dark: 0x6B78E8),
        Token(name: "accentText", light: 0x4150CF, dark: 0x9AA4F8),
        Token(name: "accentSoft", light: 0xEDEFFC, dark: 0x1E2140),
        Token(name: "onAccent", light: 0xFFFFFF, dark: 0x0E0F12),
        // State hues: Fg (text), Dot (vivid 7 pt mark), Soft (chip and banner fill).
        Token(name: "okFg", light: 0x1C7A47, dark: 0x5FD08A),
        Token(name: "okDot", light: 0x22A35E, dark: 0x3DBF72),
        Token(name: "okSoft", light: 0xE6F6EC, dark: 0x13261B),
        Token(name: "warnFg", light: 0x9A5A05, dark: 0xE8B45A),
        Token(name: "warnDot", light: 0xDB8A12, dark: 0xE09A2A),
        Token(name: "warnSoft", light: 0xFBF1DF, dark: 0x2D2412),
        Token(name: "badFg", light: 0xC42D2D, dark: 0xF27A77),
        Token(name: "badDot", light: 0xE24D4D, dark: 0xE85D5B),
        Token(name: "badSoft", light: 0xFCE9E9, dark: 0x30181A),
        Token(name: "onBad", light: 0xFFFFFF, dark: 0x0E0F12),
        // Translucent.
        Token(name: "selection", light: 0x4A58D8, dark: 0x7C88F4, lightAlpha: 0.22, darkAlpha: 0.30),
        Token(name: "scrim", light: 0x17171B, dark: 0x000000, lightAlpha: 0.20, darkAlpha: 0.45),
        // Terminal extras (ANSI magenta and cyan; the rest of the ANSI set reuses tokens above).
        Token(name: "ansiMagenta", light: 0xA15BD8, dark: 0xC48BF0),
        Token(name: "ansiCyan", light: 0x1E8FA6, dark: 0x5BC4D8),
        Token(name: "ansiWhite", light: 0xE3E3E8, dark: 0xEDEEF1),
    ]

    static func token(_ name: String) -> Token {
        guard let t = tokens.first(where: { $0.name == name }) else { preconditionFailure("unknown token \(name)") }
        return t
    }

    static var canvas: Color { color("canvas") }
    static var sidebar: Color { color("sidebar") }
    static var surface: Color { color("surface") }
    static var inset: Color { color("inset") }
    static var raised: Color { color("raised") }
    static var hover: Color { color("hover") }
    static var active: Color { color("active") }
    static var border: Color { color("border") }
    static var borderStrong: Color { color("borderStrong") }
    static var pill: Color { color("pill") }
    static var pillBorder: Color { color("pillBorder") }
    static var text: Color { color("text") }
    static var text2: Color { color("text2") }
    static var text3: Color { color("text3") }
    static var text4: Color { color("text4") }
    static var accent: Color { color("accent") }
    static var accentHover: Color { color("accentHover") }
    static var accentActive: Color { color("accentActive") }
    static var accentText: Color { color("accentText") }
    static var accentSoft: Color { color("accentSoft") }
    static var onAccent: Color { color("onAccent") }
    static var okFg: Color { color("okFg") }
    static var okDot: Color { color("okDot") }
    static var okSoft: Color { color("okSoft") }
    static var warnFg: Color { color("warnFg") }
    static var warnDot: Color { color("warnDot") }
    static var warnSoft: Color { color("warnSoft") }
    static var badFg: Color { color("badFg") }
    static var badDot: Color { color("badDot") }
    static var badSoft: Color { color("badSoft") }
    static var onBad: Color { color("onBad") }
    static var selection: Color { color("selection") }
    static var scrim: Color { color("scrim") }

    /// Chip and banner tones: foreground on its soft fill.
    static func tone(_ t: Tone) -> (fg: Color, soft: Color, dot: Color) {
        switch t {
        case .ok: return (okFg, okSoft, okDot)
        case .warn: return (warnFg, warnSoft, warnDot)
        case .bad: return (badFg, badSoft, badDot)
        case .info: return (accentText, accentSoft, accent)
        case .neutral: return (text2, inset, text3)
        }
    }
    static func tone(_ t: String?) -> Color { tone(Tone(t)).fg }

    static func color(_ name: String) -> Color { Color(nsColor: nsColor(name)) }

    /// A dynamic colour that resolves per effective appearance, so the in-app Appearance setting,
    /// sheets and popovers all pick the right value.
    static func nsColor(_ name: String) -> NSColor {
        let state = ThemeState.shared
        _ = state.revision
        let light = state.resolved(dark: false), dark = state.resolved(dark: true)
        let token = token(name)
        let increasedSystem = NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast || ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW_CONTRAST"] == "high"
        return NSColor(name: nil) { appearance in
            let theme = appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua ? dark : light
            let alpha = name == "selection" ? 1 : theme.isDark ? token.darkAlpha : token.lightAlpha
            let high = appearance.bestMatch(from: [.accessibilityHighContrastDarkAqua, .accessibilityHighContrastAqua, .darkAqua, .aqua])
            let increased = increasedSystem || high == .accessibilityHighContrastDarkAqua || high == .accessibilityHighContrastAqua
            let value = increased && ["border", "borderStrong", "pillBorder"].contains(name)
                ? AppTheme.mix(theme.chrome["surface"]!, theme.chrome["text"]!, 0.55) : theme.chrome[name]!
            return ns(value).withAlphaComponent(alpha)
        }
    }

    static func ns(_ v: UInt32) -> NSColor {
        NSColor(srgbRed: CGFloat((v >> 16) & 0xFF) / 255, green: CGFloat((v >> 8) & 0xFF) / 255,
                blue: CGFloat(v & 0xFF) / 255, alpha: 1)
    }

    static func hex(_ v: UInt32) -> String { String(format: "#%06X", v) }

    /// One device pixel.
    static var hairline: CGFloat { 1 / max(1, NSScreen.main?.backingScaleFactor ?? 2) }

    // MARK: Terminal theme (§2.1)

    static var terminalTheme: TerminalTheme {
        let state = ThemeState.shared
        return TerminalTheme(light: state.resolved(dark: false).terminal.configuration,
                             dark: state.resolved(dark: true).terminal.configuration)
    }

    // MARK: Contrast (WCAG 2.x)

    static func luminance(_ v: UInt32) -> Double {
        func ch(_ c: UInt32) -> Double {
            let s = Double(c) / 255
            return s <= 0.03928 ? s / 12.92 : pow((s + 0.055) / 1.055, 2.4)
        }
        return 0.2126 * ch((v >> 16) & 0xFF) + 0.7152 * ch((v >> 8) & 0xFF) + 0.0722 * ch(v & 0xFF)
    }

    static func contrast(_ a: UInt32, _ b: UInt32) -> Double {
        let la = luminance(a), lb = luminance(b)
        return (max(la, lb) + 0.05) / (min(la, lb) + 0.05)
    }
}

/// Status tones for chips, banners, marks and toasts.
enum Tone: String, CaseIterable {
    case ok, warn, bad, info, neutral
    init(_ raw: String?) { self = Tone(rawValue: raw ?? "") ?? .neutral }
}

// MARK: Type (§2.2)

/// The type scale. `font` is the SwiftUI font; `lineHeight` and `tracking` complete the style.
enum AType: String, CaseIterable {
    case display, title, search, heading, body, bodyMedium, small, caption, captionMedium, micro, mono, monoCaption

    var size: CGFloat { Space.scaled(baseSize) }
    private var baseSize: CGFloat {
        switch self {
        case .display: return 20
        case .title, .search: return 15
        case .heading, .body, .bodyMedium: return 13
        case .small, .mono: return 12
        case .caption, .captionMedium, .monoCaption: return 11
        case .micro: return 10
        }
    }
    var lineHeight: CGFloat { Space.scaled(baseLineHeight) }
    private var baseLineHeight: CGFloat {
        switch self {
        case .display: return 24
        case .title, .search: return 20
        case .heading, .body, .bodyMedium: return 18
        case .small, .mono: return 16
        case .caption, .captionMedium, .monoCaption: return 14
        case .micro: return 12
        }
    }
    var weight: Font.Weight {
        switch self {
        case .display, .title, .heading, .micro: return .semibold
        case .bodyMedium, .captionMedium: return .medium
        default: return .regular
        }
    }
    var tracking: CGFloat { Space.scaled(baseTracking) }
    private var baseTracking: CGFloat {
        switch self {
        case .display: return -0.4
        case .title: return -0.2
        case .micro: return 0.6
        default: return 0
        }
    }
    var isMono: Bool { self == .mono || self == .monoCaption }
    var isUppercase: Bool { self == .micro }
    static func richText(_ value: AttributedString) -> AttributedString {
        var result = value
        for run in value.runs where run.inlinePresentationIntent?.contains(.code) == true {
            result[run.range].font = .appSystem(size: 12, design: .monospaced)
        }
        return result
    }
    var font: Font { .system(size: size, weight: weight, design: isMono ? .monospaced : .default) }
}

struct ATypeModifier: ViewModifier {
    let style: AType
    func body(content: Content) -> some View {
        content.font(style.font).tracking(style.tracking)
            .lineSpacing(max(0, style.lineHeight - style.size - Space.x4))
            .textCase(style.isUppercase ? .uppercase : nil)
            .monospacedDigit()
    }
}

extension View {
    /// Applies a scale style: font, weight, tracking, line height and tabular numerals.
    func textStyle(_ style: AType) -> some View { modifier(ATypeModifier(style: style)) }
}

// MARK: Spacing (§2.3), radius (§2.4), borders (§2.5)

enum Space {
    static func scaled(_ points: CGFloat) -> CGFloat { points * ZoomState.shared.scale }
    static var x2: CGFloat { scaled(2) }
    static var x4: CGFloat { scaled(4) }
    static var x6: CGFloat { scaled(6) }
    static var x8: CGFloat { scaled(8) }
    static var x12: CGFloat { scaled(12) }
    static var x16: CGFloat { scaled(16) }
    static var x20: CGFloat { scaled(20) }
    static var x24: CGFloat { scaled(24) }
    static var x32: CGFloat { scaled(32) }
    static var x40: CGFloat { scaled(40) }
    static var gutter: CGFloat { scaled(16) }
    static var markCol: CGFloat { scaled(24) }
    static var textEdge: CGFloat { scaled(40) }
    static var rowH1: CGFloat { scaled(32) }
    static var headerH: CGFloat { scaled(44) }
    static var groupH: CGFloat { scaled(24) }
    static var cardPad: CGFloat { scaled(12) }
    static var controlGap: CGFloat { scaled(8) }
    static var formGap: CGFloat { scaled(12) }
    static var sheetPad: CGFloat { scaled(20) }
}

enum Radius {
    static let r1: CGFloat = 3, r2: CGFloat = 7, r3: CGFloat = 8, r4: CGFloat = 10, full: CGFloat = 999
}

/// A 1px divider in `border`.
struct Hairline: View {
    var axis: Axis = .horizontal
    var color: Color = P.border
    var body: some View {
        Rectangle().fill(color)
            .frame(width: axis == .vertical ? P.hairline : nil, height: axis == .horizontal ? P.hairline : nil)
    }
}

/// Whether the last input was keyboard navigation (⇥, arrows) or a click. Focus rings draw only after keyboard
/// navigation, as macOS does (§2.5); `KeyRouter` keeps it current. Previews set `AIRSHIP_FOCUS_RING=1` to force rings.
@MainActor @Observable final class AFocus {
    static let shared = AFocus()
    var viaKeyboard = ProcessInfo.processInfo.environment["AIRSHIP_FOCUS_RING"] == "1"
    static var keyboard: Bool {
        get { shared.viaKeyboard }
        set { if shared.viaKeyboard != newValue { shared.viaKeyboard = newValue } }
    }
}

/// `ASegmented` holds at most this many segments (§3.3); ⌘1–n in a sheet select them.
enum ASegmentedLimit { static let max = 4 }

/// Layout assertions for the preview harness (§10 acceptance): components report when their content is wider
/// than the space they were given, and `PreviewWindow` fails the render. Off outside previews.
@MainActor enum LayoutAssert {
    static var enabled = ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW"] == "1"
    static var violations: [String] = []
    static func check(_ name: String, content: CGFloat, available: CGFloat) {
        guard enabled, content > available + 0.5 else { return }
        let line = "\(name): content \(Int(content)) pt wider than \(Int(available)) pt"
        if !violations.contains(line) { violations.append(line); NSLog("Airship layout: %@", line) }
    }
}

struct FocusRing: ViewModifier {
    let radius: CGFloat
    let on: Bool
    @State private var focus = AFocus.shared
    @Environment(\.aPreviewState) private var preview
    func body(content: Content) -> some View {
        content.overlay {
            if (on && focus.viaKeyboard) || preview == .focus {
                RoundedRectangle(cornerRadius: radius + 2, style: .continuous)
                    .inset(by: -3).stroke(P.accent, lineWidth: 2)
                    .overlay(RoundedRectangle(cornerRadius: radius + 1, style: .continuous).inset(by: -1).stroke(P.canvas, lineWidth: P.hairline))
            }
        }
    }
}

extension View {
    /// A continuous rounded rectangle with a 1px stroke; the system's only border style.
    func stroked(_ color: Color = P.border, radius: CGFloat = Radius.r2) -> some View {
        modifier(ControlBoundary(color: color, radius: radius))
    }
    /// The 2 pt accent focus ring outside the control with a 1px canvas gap (§2.5).
    func focusRing(_ on: Bool, radius: CGFloat = Radius.r2) -> some View { modifier(FocusRing(radius: radius, on: on)) }
    /// A hairline along one edge.
    func hairline(_ edge: Edge) -> some View {
        overlay(alignment: edge == .top ? .top : edge == .bottom ? .bottom : edge == .leading ? .leading : .trailing) {
            Hairline(axis: edge == .top || edge == .bottom ? .horizontal : .vertical)
        }
    }
}

// MARK: Elevation (§2.6)

enum Elevation {
    case none, raised, float
}

struct ElevationModifier: ViewModifier {
    let level: Elevation
    @Environment(\.colorScheme) private var scheme
    func body(content: Content) -> some View {
        let dark = scheme == .dark
        let ink = dark ? Color.black : Color(nsColor: P.ns(0x17171B))
        switch level {
        case .none: content
        case .raised:
            content.shadow(color: ink.opacity(dark ? 0.40 : 0.06), radius: 1, y: 1)
                .shadow(color: ink.opacity(dark ? 0.50 : 0.10), radius: 12, y: 8)
        case .float:
            content.shadow(color: ink.opacity(dark ? 0.60 : 0.18), radius: 24, y: 16)
        }
    }
}

extension View {
    func elevation(_ level: Elevation) -> some View { modifier(ElevationModifier(level: level)) }
}

// MARK: Motion (§2.7)

enum Motion {
    static var reduced: Bool { NSWorkspace.shared.accessibilityDisplayShouldReduceMotion }
    private static func scaled(_ seconds: Double) -> Double { reduced ? seconds / 2 : seconds }
    static var hover: Animation { .easeOut(duration: scaled(0.12)) }
    static var fast: Animation { .easeOut(duration: scaled(0.16)) }
    static var panel: Animation { .easeOut(duration: scaled(0.20)) }
    static var exit: Animation { .easeIn(duration: scaled(0.12)) }
    static var spin: Animation { .linear(duration: 1.2).repeatForever(autoreverses: false) }
    static var pulse: Animation { .easeInOut(duration: 0.8).repeatForever(autoreverses: true) }
    static let arm: TimeInterval = 4
    /// Entry transition for floating surfaces: opacity with a 4 pt lift (opacity only under Reduce Motion).
    static var enter: AnyTransition {
        reduced ? .opacity : .opacity.combined(with: .offset(y: -4)).combined(with: .scale(scale: 0.98))
    }
    static var toast: AnyTransition { reduced ? .opacity : .opacity.combined(with: .offset(y: 8)) }
    static var row: AnyTransition { reduced ? .opacity : .opacity.combined(with: .offset(y: 4)) }
}

/// Increased contrast uses a full point boundary; focus rings remain a distinct keyboard affordance.
private struct ControlBoundary: ViewModifier {
    let color: Color
    let radius: CGFloat
    @Environment(\.aIncreasedContrast) private var increasedContrast
    func body(content: Content) -> some View {
        content.overlay {
            RoundedRectangle(cornerRadius: radius, style: .continuous)
                .strokeBorder(color, lineWidth: increasedContrast ? 1 : P.hairline)
                .allowsHitTesting(false)
        }
    }
}

extension EnvironmentValues {
    var aIncreasedContrast: Bool {
        colorSchemeContrast == .increased || ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW_CONTRAST"] == "high"
    }
}

extension Font {
    /// Explicit-size typography still goes through the same DesignSystem scale.
    static func appSystem(size: CGFloat, weight: Font.Weight = .regular, design: Font.Design = .default) -> Font {
        .system(size: Space.scaled(size), weight: weight, design: design)
    }
}
