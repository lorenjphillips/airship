import SwiftUI

enum AWindowChrome {
    static var usesNativeSurfaces: Bool {
        #if compiler(>=6.2)
        if #available(macOS 26, *) { return true }
        #endif
        return false
    }
}

struct AWindowBackground: ViewModifier {
    @ViewBuilder func body(content: Content) -> some View {
        #if compiler(>=6.2)
        if #available(macOS 26, *) {
            content.background(P.canvas)
                .containerBackground(P.canvas, for: .window)
                .toolbarBackgroundVisibility(.hidden, for: .windowToolbar)
        } else {
            legacy(content)
        }
        #else
        legacy(content)
        #endif
    }

    private func legacy(_ content: Content) -> some View {
        content.background(P.canvas)
            .toolbarBackground(P.canvas, for: .windowToolbar)
            .toolbarBackground(.visible, for: .windowToolbar)
    }
}

struct ASidebarBackground: ViewModifier {
    func body(content: Content) -> some View {
        content.background(AWindowChrome.usesNativeSurfaces ? Color.clear : P.sidebar)
    }
}

extension ToolbarContent {
    @ToolbarContentBuilder func airshipToolbarChrome() -> some ToolbarContent {
        #if compiler(>=6.2)
        if #available(macOS 26, *) {
            self.sharedBackgroundVisibility(.hidden)
        } else {
            self
        }
        #else
        self
        #endif
    }
}

struct APopoverChrome: ViewModifier {
    @ViewBuilder func body(content: Content) -> some View {
        if AWindowChrome.usesNativeSurfaces {
            content.background(P.raised).presentationBackground(P.raised)
        } else {
            content.modifier(ASurface(floating: true)).presentationBackground(P.raised)
        }
    }
}

struct ASheetChrome: ViewModifier {
    @Environment(\.colorScheme) private var scheme

    @ViewBuilder func body(content: Content) -> some View {
        if AWindowChrome.usesNativeSurfaces {
            content.presentationBackground(P.canvas)
        } else {
            content.clipShape(RoundedRectangle(cornerRadius: Radius.r4, style: .continuous))
                .overlay {
                    if scheme == .dark {
                        RoundedRectangle(cornerRadius: Radius.r4, style: .continuous)
                            .strokeBorder(P.borderStrong, lineWidth: 1).allowsHitTesting(false)
                    }
                }
        }
    }
}

struct ASidePanelInsets: ViewModifier {
    func body(content: Content) -> some View {
        content.safeAreaPadding(.top, 8)
            .safeAreaPadding(.horizontal, AWindowChrome.usesNativeSurfaces ? 0 : 8)
    }
}
