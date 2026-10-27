import SwiftUI

/// Sheet widths: two sizes only. `form` 480 for create and settings-like sheets, `wide` 600 for move and
/// details; `ASheet` clamps them to the presenting window − 32 (never below 280). `narrow` and `standard` are
/// the old names and both map to `form`.
enum ASheetWidth {
    case form, wide
    static let narrow = ASheetWidth.form
    static let standard = ASheetWidth.form
    var points: CGFloat { switch self { case .form: return 480; case .wide: return 600 } }
    static let minimum: CGFloat = 280
}

/// The width of the window a sheet is presented over, when the presenter can say (the main and Settings windows
/// and the preview stage set it); `ASheet` otherwise asks AppKit for the sheet's parent window.
private struct SheetPresenterWidthKey: EnvironmentKey { static let defaultValue: CGFloat? = nil }
private struct SheetPresenterHeightKey: EnvironmentKey { static let defaultValue: CGFloat? = nil }
extension EnvironmentValues {
    var sheetPresenterHeight: CGFloat? { get { self[SheetPresenterHeightKey.self] } set { self[SheetPresenterHeightKey.self] = newValue } }
    var sheetPresenterWidth: CGFloat? { get { self[SheetPresenterWidthKey.self] } set { self[SheetPresenterWidthKey.self] = newValue } }
}

/// `ASheet("Permissions", subtitle: "Studio · studio", width: .standard, busy: false) { body } footer: { … }`:
/// title row (one `title` per sheet, optional `Info`), optional one-line subtitle, hairline, scrolling body
/// with gutter (16 pt) padding, hairline, footer. ⎋ cancels through `onCancel`. Errors render in the body as an
/// `ErrorBlock`, never as a toast while the sheet is open.
struct ASheet<Content: View, Footer: View>: View {
    let title: String
    var subtitle: String? = nil
    var subtitleMono = false
    var width: ASheetWidth = .form
    var info: String? = nil
    var busy = false
    var onCancel: (() -> Void)? = nil
    private var titleTrailing: AnyView
    @ViewBuilder var content: Content
    @ViewBuilder var footer: Footer
    @State private var bodyHeight: CGFloat?
    @Environment(\.sheetPresenterWidth) private var presenterWidth
    @Environment(\.sheetPresenterHeight) private var presenterHeight
    @State private var headerHeight: CGFloat = 56
    @State private var footerHeight: CGFloat = 52
    @State private var moreBelow = false
    @Environment(\.colorScheme) private var scheme

    init<TitleTrailing: View>(_ title: String, subtitle: String? = nil, subtitleMono: Bool = false, width: ASheetWidth = .form, info: String? = nil, busy: Bool = false, onCancel: (() -> Void)? = nil, @ViewBuilder titleTrailing: () -> TitleTrailing = { EmptyView() }, @ViewBuilder content: () -> Content, @ViewBuilder footer: () -> Footer) {
        self.title = title; self.subtitle = subtitle; self.subtitleMono = subtitleMono; self.width = width; self.info = info; self.busy = busy; self.onCancel = onCancel; self.titleTrailing = AnyView(titleTrailing()); self.content = content(); self.footer = footer()
    }

    /// The sheet's width: its class, clamped to the presenting window − 32 (§3.12) when that window is known.
    private var frameWidth: CGFloat {
        guard let available = presenterWidth ?? Self.presenterWindowWidth else { return width.points }
        return max(ASheetWidth.minimum, min(width.points, available - 32))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: Space.x2) {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: Space.x12) { titleLabel; Spacer(minLength: 0); titleTrailing.fixedSize() }
                    VStack(alignment: .leading, spacing: Space.x8) { titleLabel; titleTrailing }
                }
                if let subtitle {
                    Text(subtitle).textStyle(.caption).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle)
                }
            }
            .padding(.horizontal, Space.sheetPad).padding(.top, Space.x16).padding(.bottom, Space.x12)
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { headerHeight = $0 }
            Hairline()
            // Keep 40 pt clear above and below; only the body scrolls.
            let limit = max(Space.x40, (presenterHeight ?? Self.presenterWindow?.contentLayoutRect.height ?? 760) - 80 - headerHeight - footerHeight - 2)
            ScrollView {
                VStack(alignment: .leading, spacing: Space.formGap) { content }
                    .padding(Space.sheetPad)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .environment(\.aFormFill, true)
                    .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { bodyHeight = $0 }
            }
            .onScrollGeometryChange(for: Bool.self) { $0.contentSize.height - $0.contentOffset.y - $0.containerSize.height > 1 } action: { _, v in moreBelow = v }
            .overlay(alignment: .bottom) {
                // A 16 pt fade above the pinned footer while more content is below.
                LinearGradient(colors: [P.canvas.opacity(0), P.canvas], startPoint: .top, endPoint: .bottom)
                    .frame(height: Space.gutter).opacity(moreBelow ? 1 : 0).allowsHitTesting(false)
                    .animation(Motion.hover, value: moreBelow)
            }
            .frame(height: bodyHeight.map { min($0, limit) })
            .frame(maxHeight: bodyHeight == nil ? limit : nil)
            .opacity(busy ? 0.6 : 1)
            Hairline()
            HStack(spacing: Space.controlGap) { footer }
                .padding(.horizontal, Space.sheetPad).padding(.vertical, Space.x12)
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { footerHeight = $0 }
        }
        .frame(width: frameWidth)
        .environment(\.aCompact, frameWidth < 360)
        .background(P.canvas)
        .foregroundStyle(P.text)
        .clipShape(RoundedRectangle(cornerRadius: Radius.r4, style: .continuous))
        .overlay {
            // Dark canvas is close to the scrim: a 1 px stroke keeps the edge readable.
            if scheme == .dark { RoundedRectangle(cornerRadius: Radius.r4, style: .continuous).strokeBorder(P.borderStrong, lineWidth: 1).allowsHitTesting(false) }
        }
        .onExitCommand { onCancel?() }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(title)
    }

    /// The window a sheet is attached to: the key window's sheet parent once the sheet is up, the key window
    /// itself while it is still the presenter (first layout), else the main window. Nil when no window is known,
    /// so a sheet rendered on its own (previews) keeps its class width.
    @MainActor static var presenterWindow: NSWindow? {
        let key = NSApp.keyWindow
        if let parent = key?.sheetParent { return parent }
        if let key, !key.isSheet { return key }
        return NSApp.mainWindow
    }
    @MainActor static var presenterWindowWidth: CGFloat? { presenterWindow?.frame.width }

    private var titleLabel: some View {
        HStack(spacing: Space.x6) {
            Text(title).textStyle(.title).foregroundStyle(P.text).lineLimit(1)
            if let info { Info(info) }
        }
        .fixedSize(horizontal: false, vertical: true)
    }

}

/// The standard right-aligned footer: optional leading content, Cancel ⎋ and the one primary ⌘⏎.
struct ASheetActions<Leading: View>: View {
    var cancel = "Cancel"
    let primary: String
    var primaryKind: AButtonKind = .primary
    var primaryKey: String? = "⌘⏎"
    var disabled = false
    var loading = false
    var disabledReason: String? = nil
    @ViewBuilder var leading: Leading
    let onCancel: () -> Void
    let onPrimary: () -> Void

    init(cancel: String = "Cancel", primary: String, primaryKind: AButtonKind = .primary, primaryKey: String? = "⌘⏎", disabled: Bool = false, loading: Bool = false, disabledReason: String? = nil, @ViewBuilder leading: () -> Leading, onCancel: @escaping () -> Void, onPrimary: @escaping () -> Void) {
        self.cancel = cancel; self.primary = primary; self.primaryKind = primaryKind; self.primaryKey = primaryKey; self.disabled = disabled; self.loading = loading; self.disabledReason = disabledReason; self.leading = leading(); self.onCancel = onCancel; self.onPrimary = onPrimary
    }

    var body: some View {
        leading
        Spacer(minLength: Space.x8)
        AButton(cancel, kind: .secondary, key: "⎋", action: onCancel)
        AButton(primary, kind: primaryKind, key: primaryKey, loading: loading, help: disabled ? disabledReason : nil, action: onPrimary)
            .disabled(disabled)
            .keyboardShortcut(.return, modifiers: .command)
    }
}
extension ASheetActions where Leading == EmptyView {
    init(cancel: String = "Cancel", primary: String, primaryKind: AButtonKind = .primary, primaryKey: String? = "⌘⏎", disabled: Bool = false, loading: Bool = false, disabledReason: String? = nil, onCancel: @escaping () -> Void, onPrimary: @escaping () -> Void) {
        self.init(cancel: cancel, primary: primary, primaryKind: primaryKind, primaryKey: primaryKey, disabled: disabled, loading: loading, disabledReason: disabledReason, leading: { EmptyView() }, onCancel: onCancel, onPrimary: onPrimary)
    }
}

/// Presents `content` the way the app presents sheets: centred over a `scrim`, `r4`, `shadow.float`, clamped
/// to the stage's width − 32. Used by the preview harness to show a sheet in context; the live app uses `.sheet`
/// with the same look.
struct ASheetStage<Content: View>: View {
    @ViewBuilder var content: Content
    var body: some View {
        GeometryReader { geo in
            ZStack {
                P.scrim.ignoresSafeArea()
                content.stroked(P.border, radius: Radius.r4).elevation(.float)
                    .environment(\.sheetPresenterWidth, geo.size.width)
                    .environment(\.sheetPresenterHeight, geo.size.height)
            }
            .frame(width: geo.size.width, height: geo.size.height)
        }
    }
}
