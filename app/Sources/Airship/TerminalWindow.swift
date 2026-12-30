struct TerminalWindow {
    private var visible: Bool?

    mutating func update(occlusionVisible: Bool?, minimized: Bool, hidden: Bool, apply: (Bool) -> Void) {
        let next = occlusionVisible == true && !minimized && !hidden
        guard visible != next else { return }
        visible = next
        apply(next)
    }

    static func acceptsClipboard(eventWindow: AnyObject?, window: AnyObject?, isKey: Bool,
                                 responder: AnyObject?, terminal: AnyObject, composing: Bool) -> Bool {
        guard let window else { return false }
        return isKey && eventWindow === window && responder === terminal && !composing
    }
}
