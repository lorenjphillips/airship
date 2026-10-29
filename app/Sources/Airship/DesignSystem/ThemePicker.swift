import SwiftUI

/// A miniature of the actual chrome and terminal, rather than a row of unrelated colour swatches.
struct ThemePicker: View {
    @State private var themes = ThemeState.shared
    @Environment(\.colorScheme) private var scheme
    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                ASwitch("Sync with OS", isOn: Binding(get: { themes.selection == "sync" }, set: { sync in
                    themes.choose(sync ? "sync" : themes.resolved(dark: scheme == .dark).id)
                }))
                Spacer(minLength: 8)
                Text(themes.selection == "sync" ? "Automatic" : themes.resolved(dark: scheme == .dark).name)
                    .textStyle(.caption).foregroundStyle(P.text2)
            }
            .tourAnchor(.appearance)
            if themes.selection == "sync" {
                HStack(spacing: 12) {
                    pair(dark: false)
                    pair(dark: true)
                }
            }
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 12), count: 3), spacing: 12) {
                ForEach(AppThemes.all) { theme in
                    ThemeCard(theme: theme, selected: themes.resolved(dark: scheme == .dark).id == theme.id) { themes.choose(theme.id) }
                }
            }
            Text("Themes apply to every window and terminal.").textStyle(.caption).foregroundStyle(P.text3)
        }
    }

    private func pair(dark: Bool) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            ALabel(dark ? "When dark" : "When light")
            APopup(value: AppThemes.find(dark ? themes.darkID : themes.lightID)?.name ?? "Airship",
                   items: AppThemes.all.filter { $0.isDark == dark }.map { theme in
                       AMenuItem(theme.name, id: theme.id) { themes.setPair(theme.id, dark: dark) }
                   }, selected: dark ? themes.darkID : themes.lightID)
        }
        .environment(\.aFormFill, true)
    }
}

struct ThemeCard: View {
    let theme: AppTheme
    let selected: Bool
    let action: () -> Void
    @State private var hover = false
    @FocusState private var focused: Bool
    var body: some View {
        Button(action: action) {
            VStack(alignment: .leading, spacing: 8) {
                ThemeMiniature(theme: theme).frame(height: 76)
                    .clipShape(RoundedRectangle(cornerRadius: 5, style: .continuous))
                HStack(spacing: 4) {
                    Text(theme.name).textStyle(.small).foregroundStyle(P.text).lineLimit(1)
                    Spacer(minLength: 0)
                    if selected { Image(systemName: "checkmark.circle.fill").font(.appSystem(size: 12)).foregroundStyle(P.accent) }
                }
            }
            .padding(8)
            .background(hover ? P.hover : P.surface, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
            .stroked(selected ? P.accent : P.border, radius: Radius.r3)
            .contentShape(RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
        }
        .buttonStyle(.plain).focused($focused).focusEffectDisabled().focusRing(focused, radius: Radius.r3)
        .onHover { hover = $0 }.help(theme.name + " · " + theme.family)
        .accessibilityLabel("Theme: " + theme.name).accessibilityAddTraits(selected ? .isSelected : [])
    }
}

struct ThemeMiniature: View {
    let theme: AppTheme
    var body: some View {
        HStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 2) {
                    ForEach(0..<3) { _ in Circle().fill(theme.color("text3")).frame(width: 3, height: 3) }
                }.padding(.bottom, 2)
                Text("New").font(.system(size: 6, weight: .medium))
                Text("Inbox").font(.system(size: 6)).padding(3)
                    .frame(maxWidth: .infinity, alignment: .leading).background(theme.color("active"), in: RoundedRectangle(cornerRadius: 3))
                Text("planner").font(.system(size: 6))
                Spacer(minLength: 0)
            }
            .foregroundStyle(theme.color("text2")).padding(6).frame(width: 48)
            .background(theme.color("sidebar"))
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 3) {
                    Text("Ready to continue?").font(.system(size: 6, weight: .medium)).lineLimit(1)
                    Spacer(minLength: 0)
                }
                .foregroundStyle(theme.color("text")).padding(5)
                .frame(maxWidth: .infinity).background(theme.color("surface"), in: RoundedRectangle(cornerRadius: 3))
                VStack(alignment: .leading, spacing: 3) {
                    Text("$ airship status").foregroundStyle(Color(nsColor: P.ns(theme.terminal.ansi[6])))
                    Text("● planner · working").foregroundStyle(Color(nsColor: P.ns(theme.terminal.foreground)))
                    HStack(spacing: 2) {
                        ForEach(1..<7) { index in Rectangle().fill(Color(nsColor: P.ns(theme.terminal.ansi[index]))).frame(height: 2) }
                    }
                }
                .font(.system(size: 5, design: .monospaced)).lineLimit(1)
                .padding(4).frame(maxWidth: .infinity, alignment: .leading)
                .background(Color(nsColor: P.ns(theme.terminal.background)), in: RoundedRectangle(cornerRadius: 3))
                Spacer(minLength: 0)
            }
            .padding(6)
            .background(LinearGradient(colors: [theme.color("canvas"), Color(nsColor: P.ns(theme.gradient ?? theme.chrome["canvas"]!))], startPoint: .topLeading, endPoint: .bottomTrailing))
        }
    }
}
