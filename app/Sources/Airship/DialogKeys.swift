import SwiftUI
import AppKit

/// A weak, window-scoped bridge lets the router deliver dialog keys before list navigation.
/// Fields, the sidebar, terminals, sheets and the palette keep their own input.
struct DialogKeys: NSViewRepresentable {
    var active: Bool
    var handle: (NSEvent) -> Bool
    func makeNSView(context: Context) -> KeyView {
        let view = KeyView(); Self.views.add(view); return view
    }
    func updateNSView(_ view: KeyView, context: Context) { view.active = active; view.handle = handle }
    final class KeyView: NSView {
        var active = false
        var handle: ((NSEvent) -> Bool)?
    }
    private static let views = NSHashTable<KeyView>.weakObjects()
    static func route(_ event: NSEvent) -> Bool {
        views.allObjects.first { $0.active && $0.window != nil && $0.window === event.window }?.handle?(event) ?? false
    }
}
