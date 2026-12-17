import Foundation

@main struct TerminalWheelHarness {
    static func main() {
        var wheel = TerminalWheel()
        precondition(wheel.action(delta: 1, precise: false, captured: false, shift: false) == .scroll(-3))
        precondition(wheel.action(delta: -1, precise: false, captured: false, shift: false) == .scroll(3))
        precondition(wheel.action(delta: 8, precise: true, captured: false, shift: false) == .scroll(0))
        precondition(wheel.action(delta: 8, precise: true, captured: false, shift: false) == .scroll(-1))
        precondition(wheel.action(delta: 1, precise: true, captured: true, shift: false) == .report)
        precondition(wheel.action(delta: -1, precise: false, captured: true, shift: false) == .report)
        precondition(wheel.action(delta: 1, precise: false, captured: true, shift: true) == .scroll(-3))
    }
}
