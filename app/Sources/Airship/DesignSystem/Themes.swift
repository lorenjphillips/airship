import SwiftUI
import AppKit
import GhosttyTerminal

/// Original Airship palettes, distributed under this repository's MIT license. These are curated
/// interpretations of familiar colour families, rather than copies of third-party theme files.
struct AppTheme: Identifiable {
    let id: String
    let name: String
    let family: String
    let isDark: Bool
    let chrome: [String: UInt32]
    let terminal: TerminalPalette
    var gradient: UInt32? = nil

    func color(_ token: String) -> Color { Color(nsColor: P.ns(chrome[token]!)) }

    init(_ id: String, _ name: String, _ family: String, dark: Bool, canvas: UInt32, sidebar: UInt32,
         surface: UInt32, inset: UInt32, text: UInt32, secondary: UInt32, muted: UInt32,
         accent: UInt32, ansi: [UInt32], gradient: UInt32? = nil) {
        self.id = id; self.name = name; self.family = family; isDark = dark; self.gradient = gradient
        var c = Dictionary(uniqueKeysWithValues: P.tokens.map { ($0.name, dark ? $0.dark : $0.light) })
        c.merge(["canvas": canvas, "sidebar": sidebar, "surface": surface, "inset": inset,
                 "raised": Self.mix(surface, text, dark ? 0.035 : 0), "hover": Self.mix(sidebar, text, 0.045),
                 "active": Self.mix(sidebar, text, 0.10), "selection": Self.mix(sidebar, text, 0.10),
                 "border": Self.mix(surface, text, 0.11), "borderStrong": Self.mix(surface, text, 0.22),
                 "pill": Self.mix(inset, text, dark ? 0.13 : 0), "pillBorder": Self.mix(inset, text, 0.22),
                 "text": text, "text2": secondary, "text3": muted,
                 "text4": Self.mix(sidebar, text, 0.35), "accent": accent,
                 "accentHover": Self.mix(accent, dark ? 0xFFFFFF : 0x000000, 0.10),
                 "accentActive": Self.mix(accent, dark ? 0xFFFFFF : 0x000000, 0.18),
                 "accentText": accent, "accentSoft": Self.mix(canvas, accent, dark ? 0.16 : 0.08),
                 "onAccent": dark ? 0x101116 : 0xFFFFFF], uniquingKeysWith: { _, new in new })
        // Every text tier stays AA on the surfaces it actually appears on, including warm and vivid themes.
        for key in ["text2", "text3", "accent", "accentText", "okFg", "warnFg", "badFg"] {
            let backgrounds = [canvas, sidebar, surface, c["hover"]!, inset, c["active"]!, c["accentSoft"]!,
                               key == "okFg" ? c["okSoft"]! : key == "warnFg" ? c["warnSoft"]! : key == "badFg" ? c["badSoft"]! : canvas]
            var value = c[key]!
            for _ in 0..<64 where backgrounds.contains(where: { P.contrast(value, $0) < 4.5 }) {
                value = Self.mix(value, dark ? 0xFFFFFF : 0x000000, 0.04)
            }
            c[key] = value
        }
        for key in ["accent", "accentHover", "accentActive"] {
            var value = c[key]!
            for _ in 0..<64 where P.contrast(c["onAccent"]!, value) < 4.5 {
                value = Self.mix(value, dark ? 0xFFFFFF : 0x000000, 0.04)
            }
            c[key] = value
        }
        chrome = c
        terminal = TerminalPalette(background: canvas, foreground: text, cursor: c["accent"]!,
                                   selection: Self.mix(sidebar, accent, dark ? 0.28 : 0.18), ansi: ansi)
    }

    static func mix(_ a: UInt32, _ b: UInt32, _ amount: Double) -> UInt32 {
        func channel(_ shift: UInt32) -> UInt32 {
            let first = Double((a >> shift) & 255)
            let second = Double((b >> shift) & 255)
            let value = first * (1.0 - amount) + second * amount
            return UInt32(value.rounded())
        }
        return channel(16) << 16 | channel(8) << 8 | channel(0)
    }
}

struct TerminalPalette {
    let background: UInt32
    let foreground: UInt32
    let cursor: UInt32
    let selection: UInt32
    /// ANSI 0–15, including explicitly curated bright variants.
    let ansi: [UInt32]

    var configuration: TerminalConfiguration {
        func h(_ value: UInt32) -> String { String(format: "%06X", value) }
        var c = TerminalConfiguration().background(h(background)).foreground(h(foreground))
            .cursorColor(h(cursor)).selectionBackground(h(selection)).selectionForeground(h(foreground))
        for (i, value) in ansi.enumerated() { c = c.palette(i, color: h(value)) }
        return c
    }
}

enum AppThemes {
    static let all: [AppTheme] = [
        AppTheme("airship-dark", "Airship Dark", "Neutral charcoal", dark: true, canvas: 0x111111, sidebar: 0x181818, surface: 0x1B1B1B, inset: 0x222222,
                 text: 0xEBEBEB, secondary: 0xABABAB, muted: 0x909090, accent: 0x9CB5CE,
                 ansi: [0x171820,0xE9767B,0x68BD91,0xD9B16C,0x8F9CF1,0xBF94DD,0x73C2CD,0xD9DDE7,0x737989,0xFF9B9E,0x91D5B1,0xF0CF93,0xB2BCFF,0xD9B8F2,0x9BDCE4,0xF5F6FA]),
        AppTheme("airship-light", "Airship Light", "Neutral paper", dark: false, canvas: 0xFCFCFC, sidebar: 0xF2F2F2, surface: 0xFFFFFF, inset: 0xEBEBEB,
                 text: 0x202020, secondary: 0x606060, muted: 0x6B6B6B, accent: 0x3F647F,
                 ansi: [0x282A35,0xAD3546,0x28734D,0x92651C,0x4D59CD,0x8953AC,0x216E83,0xCBD0DA,0x747887,0xC34255,0x36875F,0xA5782D,0x616DDE,0xA16ABF,0x37869A,0xE6E9F0]),
        AppTheme("midnight", "Midnight", "Deep blue", dark: true, canvas: 0x0C1220, sidebar: 0x111A2C, surface: 0x172239, inset: 0x1B2942,
                 text: 0xE3EBF9, secondary: 0xA7B8D3, muted: 0x8D9FBF, accent: 0x91B8FA,
                 ansi: [0x121B2B,0xED8795,0x7AC7AC,0xDBBB7B,0x82ACED,0xB8A0EC,0x79C9DA,0xCAD7ED,0x647A9B,0xF7A0AC,0x9BDCC2,0xF0D19D,0xA5C8FF,0xD2BEFF,0xA0E0ED,0xF1F6FF]),
        AppTheme("graphite", "Graphite", "Carbon neutral", dark: true, canvas: 0x171819, sidebar: 0x1E2022, surface: 0x252729, inset: 0x2D3033,
                 text: 0xF0F1F2, secondary: 0xB1B7BC, muted: 0x9AA2A9, accent: 0xABC6DA,
                 ansi: [0x1D2023,0xDF8B90,0x98BBA3,0xC8B58A,0x9EBCD1,0xB8A3C8,0x96C4CA,0xCFD4D9,0x7A858F,0xF3A9AD,0xB5D1BE,0xE2CFAB,0xBCD6EA,0xD0BDDF,0xB3DDE2,0xF5F7F9]),
        AppTheme("velvet", "Velvet", "Violet nocturne", dark: true, canvas: 0x211E2E, sidebar: 0x282437, surface: 0x302B42, inset: 0x393149,
                 text: 0xF2EDF8, secondary: 0xBEB2D2, muted: 0xA99BC0, accent: 0xC1A0F4,
                 ansi: [0x282337,0xED7D9B,0x8FD7AA,0xDECC8E,0xABACFA,0xD69DE5,0x86D3DF,0xE2D9F0,0x857593,0xFFA2B9,0xB1EDC4,0xF4E2AE,0xC6C5FF,0xEDBAF7,0xAAE9F1,0xFAF5FF]),
        AppTheme("fjord", "Fjord", "Arctic slate", dark: true, canvas: 0x252D38, sidebar: 0x2D3744, surface: 0x34404F, inset: 0x3C495B,
                 text: 0xE9EFF4, secondary: 0xBAC8D4, muted: 0xA7B6C7, accent: 0x9BD2DC,
                 ansi: [0x2C3542,0xD28B97,0xA5C6A1,0xD8C493,0x92B4D4,0xB4A0C7,0x95C9CC,0xD5DFE8,0x708297,0xEAA4AF,0xC0DEBA,0xF1DFAD,0xB0CFEA,0xD2BCE2,0xB1E3E5,0xF0F6FC]),
        AppTheme("solar-dark", "Solar Dark", "Petrol and parchment", dark: true, canvas: 0x09272F, sidebar: 0x103039, surface: 0x183A43, inset: 0x20454D,
                 text: 0xE2EBE4, secondary: 0xB2C7C4, muted: 0x9DB5B2, accent: 0x82C6DD,
                 ansi: [0x0C2D35,0xDB7E76,0xA4B973,0xCFB36C,0x79B4D5,0xB79BCB,0x71C0B9,0xD0DDD2,0x688D8E,0xF2988F,0xC1D58F,0xEACD89,0x9BCFEA,0xD1B7E2,0x93DBD2,0xF1F1DA]),
        AppTheme("solar-light", "Solar Light", "Paper and sea glass", dark: false, canvas: 0xF9F4E5, sidebar: 0xF0EAD8, surface: 0xFFFBEF, inset: 0xE7E1D0,
                 text: 0x304B52, secondary: 0x536C70, muted: 0x657A7A, accent: 0x256C9A,
                 ansi: [0x304B52,0xAD4548,0x526F32,0x93631F,0x256C9A,0x8B599E,0x267976,0xD5D3C1,0x7E8D8A,0xC15A58,0x6B8742,0xAA7B35,0x4085B1,0xA773B6,0x429390,0xF7F2DD]),
        AppTheme("grove", "Grove", "Earthy olive", dark: true, canvas: 0x24251F, sidebar: 0x2C2E26, surface: 0x35372E, inset: 0x404237,
                 text: 0xEEEAD9, secondary: 0xC4C4AA, muted: 0xB1B396, accent: 0xA7C5B3,
                 ansi: [0x2A2C23,0xDB897D,0xAFBE7C,0xD5BA77,0x8CB7B1,0xBF9AB4,0x95BFA2,0xDCD8C3,0x83856D,0xF2A294,0xC9D99A,0xEED69A,0xABD2CB,0xD9B6CE,0xB2DABD,0xF9F2DC]),
        AppTheme("cyber-wave", "Cyber Wave", "Electric dusk", dark: true, canvas: 0x171329, sidebar: 0x201A35, surface: 0x2A2342, inset: 0x352C50,
                 text: 0xF4EDFF, secondary: 0xC8B9DC, muted: 0xB3A2CD, accent: 0xC5A0FF,
                 ansi: [0x221932,0xF183BA,0x89DFBB,0xDCC990,0x93ADFA,0xE394F2,0x7ADBE2,0xE8D9FA,0x8870A4,0xFFA8D4,0xAFF6D5,0xF4E1AF,0xB6C9FF,0xF9B7FF,0xA2F2F6,0xFCF5FF], gradient: 0x252747),
    ]
    /// Also used by the headless preview audit on machines without XCTest.
    static func validationFailures() -> [String] {
        var failures: [String] = []
        for theme in all {
            if Set(theme.chrome.keys) != Set(P.tokens.map(\.name)) || theme.terminal.ansi.count != 16 {
                failures.append("\(theme.id): incomplete palette")
            }
            for fg in ["text", "text2", "text3", "accent", "accentText", "okFg", "warnFg", "badFg"] {
                for bg in ["canvas", "sidebar", "surface", "hover", "inset", "active"] {
                    if P.contrast(theme.chrome[fg]!, theme.chrome[bg]!) < 4.5 { failures.append("\(theme.id): \(fg) on \(bg)") }
                }
            }
            for bg in ["accent", "accentHover", "accentActive"] {
                if P.contrast(theme.chrome["onAccent"]!, theme.chrome[bg]!) < 4.5 { failures.append("\(theme.id): onAccent on \(bg)") }
            }
        }
        return failures
    }
    static func find(_ id: String) -> AppTheme? { all.first { $0.id == id } }
}

/// Observable preferences: changing a theme invalidates token consumers without rebuilding the view tree
/// or the terminal's identity. NSColor providers capture immutable palettes, safe for AppKit to resolve.
@Observable final class ThemeState {
    static let shared = ThemeState()
    static let key = "theme"
    var selection: String
    var lightID: String
    var darkID: String
    var revision = 0
    @ObservationIgnored private let defaults: UserDefaults
    @ObservationIgnored private let preview: Bool

    init(defaults: UserDefaults = .standard, env: [String: String] = ProcessInfo.processInfo.environment) {
        self.defaults = defaults
        preview = env["AIRSHIP_PREVIEW"] == "1"
        let legacy = preview ? nil : defaults.string(forKey: Appearance.key).flatMap(Appearance.init(rawValue:)).map { $0 == .system ? "sync" : $0 == .light ? "airship-light" : "airship-dark" }
        selection = env["AIRSHIP_THEME"] ?? (preview ? nil : defaults.string(forKey: Self.key)) ?? legacy ?? (preview && env["AIRSHIP_APPEARANCE"] == "light" ? "airship-light" : "airship-dark")
        lightID = (preview ? nil : defaults.string(forKey: "lightTheme")) ?? "airship-light"
        darkID = (preview ? nil : defaults.string(forKey: "darkTheme")) ?? "airship-dark"
        if selection != "sync", AppThemes.find(selection) == nil { selection = "airship-dark" }
        if AppThemes.find(lightID)?.isDark != false { lightID = "airship-light" }
        if AppThemes.find(darkID)?.isDark != true { darkID = "airship-dark" }
    }

    func resolved(dark: Bool) -> AppTheme {
        if let explicit = AppThemes.find(selection) { return explicit }
        return AppThemes.find(dark ? darkID : lightID).flatMap { $0.isDark == dark ? $0 : nil }
            ?? AppThemes.find(dark ? "airship-dark" : "airship-light")!
    }

    @MainActor func choose(_ id: String) {
        guard id == "sync" || AppThemes.find(id) != nil else { return }
        selection = id
        if !preview { defaults.set(id, forKey: Self.key) }
        if id == "sync" && !preview { defaults.set(Appearance.system.rawValue, forKey: Appearance.key) }
        apply()
    }

    @MainActor func setPair(_ id: String, dark: Bool) {
        guard let theme = AppThemes.find(id), theme.isDark == dark else { return }
        if dark { darkID = id } else { lightID = id }
        if !preview { defaults.set(id, forKey: dark ? "darkTheme" : "lightTheme") }
        apply()
    }

    var nsAppearance: NSAppearance? {
        if let theme = AppThemes.find(selection) { return NSAppearance(named: theme.isDark ? .darkAqua : .aqua) }
        return Appearance.stored().nsAppearance
    }

    @MainActor func apply() {
        revision += 1
        let base = nsAppearance
        let highContrast = ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW_CONTRAST"] == "high"
        let dark = base?.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
        let a = highContrast ? NSAppearance(named: dark ? .accessibilityHighContrastDarkAqua : .accessibilityHighContrastAqua) : base
        let app = NSApplication.shared
        app.appearance = a
        for window in app.windows {
            window.appearance = a
            window.backgroundColor = P.nsColor("canvas")
            window.contentView?.needsDisplay = true
        }
    }

    @MainActor func followAppearance(_ appearance: Appearance) {
        switch appearance {
        case .system: selection = "sync"
        case .light: selection = lightID
        case .dark: selection = darkID
        }
        if !preview { defaults.set(selection, forKey: Self.key) }
        apply()
    }
}

struct ThemeBackdrop: View {
    @Environment(\.colorScheme) private var scheme
    var body: some View {
        let t = ThemeState.shared.resolved(dark: scheme == .dark)
        LinearGradient(colors: [t.color("canvas"), Color(nsColor: P.ns(t.gradient ?? t.chrome["canvas"]!))],
                       startPoint: .topLeading, endPoint: .bottomTrailing)
    }
}
