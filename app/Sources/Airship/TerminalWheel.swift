import Foundation

struct TerminalWheel {
    enum Action: Equatable {
        case report
        case scroll(Int)
    }

    private var remainder: CGFloat = 0

    mutating func action(delta: CGFloat, precise: Bool, captured: Bool, shift: Bool) -> Action {
        if captured && !shift {
            remainder = 0
            return .report
        }
        if !precise { remainder = 0 }
        remainder -= precise ? delta / 16 : delta * 3
        let lines = Int(remainder)
        remainder -= CGFloat(lines)
        return .scroll(lines)
    }
}
