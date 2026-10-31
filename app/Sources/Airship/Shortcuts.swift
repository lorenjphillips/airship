import SwiftUI
import AppKit

// The one keyboard table (docs/design/system.md §8). The menu bar, the context menus, the palette's key
// caps, every tooltip and the ⌘/ reference read from `Shortcuts.all`; `KeyRouter` routes the list-scoped
// chords after checking the first responder, so nothing is ever taken from a text field or the agent.

extension Notification.Name {
    /// Requests for the visible conversation; receivers never attach a runtime.
    static let airshipChatAction = Notification.Name("airshipChatAction")
    static let airshipSessionChip = Notification.Name("airshipSessionChip")
    static let airshipFocusTerminal = Notification.Name("airshipFocusTerminal")
    static let airshipFocusList = Notification.Name("airshipFocusList")
    static let airshipFocusFilter = Notification.Name("airshipFocusFilter")
    /// Type `object` (a String) into the open terminal as a paste: dropped or inserted file paths.
    static let airshipPasteTerminal = Notification.Name("airshipPasteTerminal")
}

// MARK: Chords

/// Modifier set with a stable order for display (⌃ ⌥ ⇧ ⌘) and matching.
struct Mods: OptionSet, Hashable {
    let rawValue: Int
    static let control = Mods(rawValue: 1), option = Mods(rawValue: 2), shift = Mods(rawValue: 4), command = Mods(rawValue: 8)

    init(rawValue: Int) { self.rawValue = rawValue }
    init(_ flags: NSEvent.ModifierFlags) {
        var m = Mods()
        if flags.contains(.control) { m.insert(.control) }
        if flags.contains(.option) { m.insert(.option) }
        if flags.contains(.shift) { m.insert(.shift) }
        if flags.contains(.command) { m.insert(.command) }
        self = m
    }
    var display: String {
        (contains(.control) ? "⌃" : "") + (contains(.option) ? "⌥" : "") + (contains(.shift) ? "⇧" : "") + (contains(.command) ? "⌘" : "")
    }
    var event: EventModifiers {
        var e: EventModifiers = []
        if contains(.control) { e.insert(.control) }
        if contains(.option) { e.insert(.option) }
        if contains(.shift) { e.insert(.shift) }
        if contains(.command) { e.insert(.command) }
        return e
    }
}

/// One key with modifiers. `key` is the display form: a letter, a punctuation mark, a digit, `1–9` for a
/// digit range, or one of ⏎ ⌫ ⎋ ↑ ↓ ← → ␣ ⇥.
struct Chord: Hashable, CustomStringConvertible {
    let key: String
    let mods: Mods
    init(_ key: String, _ mods: Mods = .command) { self.key = key; self.mods = mods }

    var description: String { mods.display + key }
    /// "1–9" or "1–7": the digits this chord stands for.
    var digitRange: ClosedRange<Int>? {
        let parts = key.split(separator: "–")
        guard parts.count == 2, let lo = Int(parts[0]), let hi = Int(parts[1]), lo >= 1, hi <= 9, lo <= hi else { return nil }
        return lo...hi
    }
    var isDigitRange: Bool { digitRange != nil }
    /// One chord per digit for a range; the chord itself otherwise.
    var expanded: [Chord] { digitRange.map { $0.map { Chord(String($0), mods) } } ?? [self] }

    private static let codes: [String: UInt16] = ["⏎": 36, "⌫": 51, "⎋": 53, "↑": 126, "↓": 125, "←": 123, "→": 124, "␣": 49, "⇥": 48]
    private static let equivalents: [String: KeyEquivalent] = ["⏎": .return, "⌫": .delete, "⎋": .escape, "↑": .upArrow, "↓": .downArrow, "←": .leftArrow, "→": .rightArrow, "␣": .space, "⇥": .tab]

    /// The SwiftUI key for a menu item; nil for digit ranges (expanded by the caller).
    var keyEquivalent: KeyEquivalent? {
        if isDigitRange { return nil }
        if let k = Chord.equivalents[key] { return k }
        return key.count == 1 ? KeyEquivalent(Character(key.lowercased())) : nil
    }

    /// Matches an AppKit event; for digit ranges returns the digit (1…9), otherwise 0 when matched, nil when not.
    func match(_ e: NSEvent) -> Int? {
        let flags = e.modifierFlags.intersection(.deviceIndependentFlagsMask).subtracting([.numericPad, .function, .capsLock])
        let actual = Mods(flags)
        let shiftedPlus = key == "=" && mods == .command && actual == [.shift, .command]
        guard actual == mods || shiftedPlus else { return nil }
        if let code = Chord.codes[key] { return e.keyCode == code ? 0 : nil }
        let typed = (e.charactersIgnoringModifiers ?? "").lowercased()
        if let range = digitRange { if let n = Int(typed), range.contains(n) { return n }; return nil }
        switch key {
        case ".": return typed == "." || typed == ">" ? 0 : nil
        case ",": return typed == "," || typed == "<" ? 0 : nil
        case "[": return typed == "[" || typed == "{" ? 0 : nil
        case "]": return typed == "]" || typed == "}" ? 0 : nil
        case "=": return typed == "=" || typed == "+" ? 0 : nil
        case "-": return typed == "-" || typed == "_" ? 0 : nil
        default: return typed == key.lowercased() ? 0 : nil
        }
    }
}

// MARK: The table

/// Where a shortcut is live (§8.1 rule 4 and §8.3).
enum ShortcutScope: String, CaseIterable {
    case global, chat, find, slash, list, rows, needsYou, dialog, terminal, sheet, palette, settings, controls, tour, explorer
    var title: String {
        switch self {
        case .explorer: return "Explorer"; case .chat: return "Conversation"; case .controls: return "Controls"; case .tour: return "Tour"
        case .global: return "General"; case .list: return "List"; case .rows: return "Panes & history"; case .needsYou: return "Needs you"; case .terminal: return "Terminal"
        case .dialog: return "Dialog choices"
        case .find: return "Conversation find"
        case .slash: return "Composer commands"
        case .sheet: return "Sheets"; case .palette: return "Palette"; case .settings: return "Settings"
        }
    }
}

/// The menu bar menu an action lives in (§6.11).
enum ShortcutMenu: String, CaseIterable {
    case app = "Airship", file = "File", edit = "Edit", unit = "Unit", host = "Host", needsYou = "Needs You", go = "Go", view = "View", help = "Help", none = ""
}

enum ShortcutID: String, CaseIterable {
    // Global
    case chatMode, palette, shortcuts, settings, new, newOrchestrator, newLane, newAgent, addHost, reconnect, close, closeWindow, toggleTerminal, toggleExplorer
    case findNext, findPrevious, findClose, historySearch, savedDrafts
    case filter, focusList, focusTerminal, unitN, hostN, nextUnit, previousUnit, nextDecision, previousDecision, acceptAll, copyCommand
    case fontBigger, fontSmaller, fontReset, escape, undoAction, tour, appearance, snoozeEvacuate
    // Conversation; plain keys remain local to the focused control.
    case takeOver, attachFiles, focusComposer, interruptTurn, chatSend, chatNewline, chatLatest, chatEarlier, toolToggle, copyLastReply, sessionNext, sessionPrevious
    case slashOpen, slashNext, slashPrevious, slashComplete, slashClose
    case explorerOpen, explorerInsert, explorerCopy, explorerReveal, explorerHidden, explorerOrigin
    case usage, controlActivate, controlMenu, tourNext, tourBack, tourClose
    // List (unit)
    case openTerminal, openShell, sendMessage, details, modelContext, refreshContext, autoNudges, restart, rename, move, copyName, stop, closeToHistory
    case selectDown, selectUp, selectFirst, selectLast, cardContext
    // List (host)
    case permissions, hostModels, doctor, reap, evacuate, removeHost
    // Other panes, history and move rows (handled by the focused row)
    case rowPrimary, paneAdopt, paneAdoptAs, historyForget, moveBringBack, moveAnotherHost
    // Needs you
    case accept, chooseOption
    case dialogChoice, dialogNext, dialogPrevious, dialogConfirm, dialogComposer
    // Terminal
    case terminalCopy, terminalPaste
    // Sheets, palette, Settings (reference; handled where they live)
    case sheetCancel, sheetPrimary, sheetSegment, sheetCheckAgain, sheetFields, sheetCopyReport
    case paletteMove, paletteJump, paletteRun, paletteRunKeep, paletteClose
    case settingsPane, iconPicker, runtimeSignIn
    // System (shown, never bound)
    case fullScreen, minimize, hide, quit, toggleSidebar
}

struct Shortcut: Identifiable, Hashable {
    let id: ShortcutID
    let title: String
    let chord: Chord?
    let scope: ShortcutScope
    var menu: ShortcutMenu = .none
    /// Alternative keys shown in the ⌘/ reference ("⎋ / ⌘.").
    var alternates: [String] = []
    /// Bound as a menu key equivalent. Off for keys without ⌘ (⏎, ↑↓, digits) which only the router sees.
    var bindsInMenu = true
    /// The ⌘ chord the menu bar binds when `chord` is a list key (Details: Space in the list, ⌘I in the menu).
    var menuChord: Chord? = nil
    var destructive = false
    /// macOS owns it; listed for completeness and never bound by the app.
    var system = false
    /// Not implemented in this build; shown nowhere (kept so the table stays the spec's).
    var reference = false
    /// An intentional menu-only action must explain why it has no dedicated chord.
    var noKeyReason: String? = nil

    var keys: [String] { (chord.map { [$0.description] } ?? []) + alternates }
    var key: String? { chord?.description }
    /// What the menu bar binds: the menu chord when one is set, else the chord itself.
    var menuEquivalent: Chord? { menuChord ?? chord }
}

enum Shortcuts {
    static let all: [Shortcut] = [
        Shortcut(id: .slashOpen, title: "Commands at Message Start", chord: Chord("/", []), scope: .slash, bindsInMenu: false),
        Shortcut(id: .slashNext, title: "Next Command", chord: Chord("↓", []), scope: .slash, bindsInMenu: false),
        Shortcut(id: .slashPrevious, title: "Previous Command", chord: Chord("↑", []), scope: .slash, bindsInMenu: false),
        Shortcut(id: .slashComplete, title: "Complete Command", chord: Chord("⇥", []), scope: .slash, alternates: ["⏎"], bindsInMenu: false),
        Shortcut(id: .slashClose, title: "Close Commands", chord: Chord("⎋", []), scope: .slash, bindsInMenu: false),
        Shortcut(id: .chatMode, title: "Switch Chat / Terminal", chord: Chord("J", [.command, .shift]), scope: .global, menu: .view),
        Shortcut(id: .focusComposer, title: "Focus Composer", chord: Chord("L", [.shift, .command]), scope: .global, menu: .go),
        Shortcut(id: .attachFiles, title: "Attach files", chord: nil, scope: .controls, bindsInMenu: false, noKeyReason: "Composer attach button; Tab then Space. Paste files or images with the standard Paste command."),
        Shortcut(id: .interruptTurn, title: "Interrupt turn", chord: Chord(".", [.control, .shift, .command]), scope: .chat, bindsInMenu: false),
        Shortcut(id: .takeOver, title: "Take over", chord: nil, scope: .controls, bindsInMenu: false, noKeyReason: "Explicit per-session control; use Tab and Space on Take over."),
        Shortcut(id: .chatSend, title: "Send", chord: Chord("⏎"), scope: .chat, alternates: ["⏎"], bindsInMenu: false),
        Shortcut(id: .chatNewline, title: "New Line", chord: Chord("⏎", .shift), scope: .chat, bindsInMenu: false),
        Shortcut(id: .chatLatest, title: "Jump to Latest", chord: Chord("↓", [.option, .shift, .command]), scope: .chat, menu: .go),
        Shortcut(id: .chatEarlier, title: "Earlier History", chord: Chord("↑", [.option, .shift, .command]), scope: .chat, menu: .go),
        Shortcut(id: .toolToggle, title: "Expand / Collapse Tool", chord: Chord("L", [.control, .command]), scope: .chat, menu: .view),
        Shortcut(id: .copyLastReply, title: "Copy Last Reply", chord: Chord("C", [.control, .shift, .command]), scope: .chat, menu: .edit),
        Shortcut(id: .sessionNext, title: "Next Session Chip", chord: Chord("]", [.shift, .command]), scope: .chat, menu: .go),
        Shortcut(id: .sessionPrevious, title: "Previous Session Chip", chord: Chord("[", [.shift, .command]), scope: .chat, menu: .go),
        Shortcut(id: .controlActivate, title: "Activate Focused Control", chord: Chord("␣", []), scope: .controls, alternates: ["⏎"], bindsInMenu: false),
        Shortcut(id: .controlMenu, title: "Navigate Open Menu", chord: Chord("↓", []), scope: .controls, alternates: ["↑", "⎋ closes"], bindsInMenu: false),
        Shortcut(id: .tourNext, title: "Next Tour Step", chord: Chord("⏎", []), scope: .tour, alternates: ["→"], bindsInMenu: false),
        Shortcut(id: .tourBack, title: "Previous Tour Step", chord: Chord("←", []), scope: .tour, bindsInMenu: false),
        Shortcut(id: .tourClose, title: "Close Tour", chord: Chord("⎋", []), scope: .tour, alternates: ["⌘."], bindsInMenu: false),
        Shortcut(id: .explorerOpen, title: "Open File or Folder", chord: Chord("O"), scope: .explorer, alternates: ["⏎"], bindsInMenu: false),
        Shortcut(id: .explorerInsert, title: "Insert Path in Session", chord: Chord("⏎"), scope: .explorer, bindsInMenu: false),
        Shortcut(id: .explorerCopy, title: "Copy Path", chord: Chord("C"), scope: .explorer, bindsInMenu: false),
        Shortcut(id: .explorerReveal, title: "Reveal in Finder", chord: Chord("R", [.shift, .command]), scope: .explorer, bindsInMenu: false),
        Shortcut(id: .explorerHidden, title: "Show Hidden Files", chord: Chord(".", [.shift, .command]), scope: .explorer, bindsInMenu: false),
        Shortcut(id: .explorerOrigin, title: "Reveal Unit Folder", chord: Chord("O", [.control, .command]), scope: .explorer, bindsInMenu: false),
        Shortcut(id: .usage, title: "Usage", chord: nil, scope: .controls, bindsInMenu: false, noKeyReason: "Always available in the sidebar footer."),
        Shortcut(id: .findNext, title: "Find Next", chord: Chord("G"), scope: .chat, menu: .edit),
        Shortcut(id: .findPrevious, title: "Find Previous", chord: Chord("G", [.shift, .command]), scope: .chat, menu: .edit),
        Shortcut(id: .findClose, title: "Close Find", chord: Chord("⎋", []), scope: .find, bindsInMenu: false),
        Shortcut(id: .historySearch, title: "Search Conversations…", chord: Chord("F", [.shift, .command]), scope: .global, menu: .edit),
        Shortcut(id: .savedDrafts, title: "Saved Drafts…", chord: nil, scope: .global, menu: .edit, noKeyReason: "Recover unsent text and attachments from the Edit menu or palette."),
        // Global (§8.2)
        Shortcut(id: .palette, title: "Search", chord: Chord("K"), scope: .global, menu: .go),
        Shortcut(id: .shortcuts, title: "Keyboard Shortcuts", chord: Chord("/"), scope: .global, menu: .help),
        Shortcut(id: .settings, title: "Settings…", chord: Chord(","), scope: .global, menu: .app),
        Shortcut(id: .new, title: "New Orchestrator", chord: Chord("N"), scope: .global, menu: .file),
        Shortcut(id: .newOrchestrator, title: "New Orchestrator (alt)", chord: Chord("N", [.shift, .command]), scope: .global, menu: .file),
        Shortcut(id: .newLane, title: "New Lane", chord: Chord("N", [.control, .command]), scope: .global, menu: .file),
        Shortcut(id: .newAgent, title: "New Agent", chord: Chord("N", [.option, .command]), scope: .global, menu: .file),
        Shortcut(id: .addHost, title: "Add Machine…", chord: Chord("N", [.option, .shift, .command]), scope: .global, menu: .file),
        Shortcut(id: .close, title: "Close", chord: Chord("W"), scope: .global, menu: .file),
        Shortcut(id: .closeWindow, title: "Close Window", chord: Chord("W", [.shift, .command]), scope: .global, menu: .file),
        Shortcut(id: .copyCommand, title: "Copy Command", chord: Chord("C", [.shift, .command]), scope: .global, menu: .edit),   // ⌥⌘C is Copy Style (§8.4)
        Shortcut(id: .undoAction, title: "Undo Last Action", chord: Chord("Z"), scope: .list, menu: .edit, bindsInMenu: false),   // one Edit › Undo item; visible unit recovery takes priority, permission undo yields to fields
        Shortcut(id: .reconnect, title: "Reconnect", chord: Chord("R"), scope: .global, menu: .view),
        Shortcut(id: .toggleTerminal, title: "Show Terminal", chord: Chord("T", [.control, .command]), scope: .global, menu: .view),   // ⌥⌘T is Show/Hide Toolbar (§8.4)
        Shortcut(id: .toggleExplorer, title: "Show Explorer", chord: Chord("E", [.shift, .command]), scope: .global, menu: .view),   // ⌘E is Use Selection for Find (§8.4)
        Shortcut(id: .filter, title: "Find…", chord: Chord("F"), scope: .global, menu: .go),
        Shortcut(id: .fontBigger, title: "Zoom In", chord: Chord("="), scope: .global, menu: .view, alternates: ["⌘+"]),
        Shortcut(id: .fontSmaller, title: "Zoom Out", chord: Chord("-"), scope: .global, menu: .view),
        Shortcut(id: .fontReset, title: "Actual Size", chord: Chord("0"), scope: .global, menu: .view),
        Shortcut(id: .focusList, title: "Focus List", chord: Chord("←", [.option, .command]), scope: .global, menu: .go),
        Shortcut(id: .focusTerminal, title: "Focus Terminal", chord: Chord("→", [.option, .command]), scope: .global, menu: .go),
        Shortcut(id: .nextUnit, title: "Next Unit", chord: Chord("↓", [.option, .command]), scope: .global, menu: .go),
        Shortcut(id: .previousUnit, title: "Previous Unit", chord: Chord("↑", [.option, .command]), scope: .global, menu: .go),
        Shortcut(id: .unitN, title: "Unit 1–9", chord: Chord("1–9"), scope: .global, menu: .go),
        Shortcut(id: .hostN, title: "Host 1–7", chord: Chord("1–7", [.option, .command]), scope: .global, menu: .go),   // ⌥⌘8 is Zoom (§8.4)
        Shortcut(id: .nextDecision, title: "Next", chord: Chord("J", [.option, .command]), scope: .global, menu: .needsYou),   // ⌘J is Jump to Selection (§8.4)
        Shortcut(id: .previousDecision, title: "Previous", chord: Chord("J", [.option, .shift, .command]), scope: .global, menu: .needsYou),
        Shortcut(id: .acceptAll, title: "Accept All", chord: Chord("A", [.shift, .command]), scope: .global, menu: .needsYou),
        Shortcut(id: .escape, title: "Dismiss", chord: Chord("⎋", []), scope: .global, alternates: ["⌘."], bindsInMenu: false),   // ⌘. is cancel everywhere (§8.4)
        Shortcut(id: .tour, title: "Take the Tour", chord: Chord("T"), scope: .global, menu: .help),   // ⌘T: the app has no tabs
        Shortcut(id: .appearance, title: "Appearance 1–3", chord: Chord("1–3", [.control, .command]), scope: .global, menu: .view),   // System · Light · Dark
        Shortcut(id: .snoozeEvacuate, title: "Snooze Evacuate Offer", chord: Chord("E", [.option, .shift, .command]), scope: .global, bindsInMenu: false),   // live while the banner shows; ⇧ widens ⌥⌘E
        // List: unit actions (§8.3)
        Shortcut(id: .openShell, title: "Open Shell", chord: nil, scope: .list, menu: .unit, noKeyReason: "Secondary unit menu action; opens a separate login shell window."),
        Shortcut(id: .openTerminal, title: "Open Terminal", chord: Chord("⏎", []), scope: .list, menu: .unit, alternates: ["⌘O"], menuChord: Chord("O")),
        Shortcut(id: .sendMessage, title: "Send Message…", chord: Chord("⏎"), scope: .list, menu: .unit),
        Shortcut(id: .details, title: "Details", chord: Chord("␣", []), scope: .list, menu: .unit, alternates: ["⌘I"], menuChord: Chord("I")),
        Shortcut(id: .modelContext, title: "Model & Context…", chord: Chord(",", [.option, .command]), scope: .list, menu: .unit),
        Shortcut(id: .refreshContext, title: "Refresh Context", chord: Chord("R", [.option, .command]), scope: .list, menu: .unit),
        Shortcut(id: .autoNudges, title: "Auto Nudges", chord: Chord("A", [.option, .command]), scope: .list, menu: .unit),
        Shortcut(id: .restart, title: "Restart", chord: Chord("R", [.control, .command]), scope: .list, menu: .unit),
        Shortcut(id: .rename, title: "Rename…", chord: Chord("R", [.shift, .command]), scope: .list, menu: .unit),
        Shortcut(id: .move, title: "Move…", chord: Chord("M", [.shift, .command]), scope: .list, menu: .unit),
        Shortcut(id: .copyName, title: "Copy Name", chord: Chord("C"), scope: .list, menu: .unit, bindsInMenu: false),   // Edit › Copy owns the menu equivalent
        Shortcut(id: .stop, title: "Stop", chord: Chord(".", [.control, .command]), scope: .list, menu: .unit, destructive: true),   // ⌘. is Cancel on macOS (§8.4)
        Shortcut(id: .closeToHistory, title: "Close to History", chord: Chord("⌫"), scope: .list, menu: .unit, destructive: true),
        Shortcut(id: .selectDown, title: "Select next", chord: Chord("↓", []), scope: .list, bindsInMenu: false),
        Shortcut(id: .selectUp, title: "Select previous", chord: Chord("↑", []), scope: .list, bindsInMenu: false),
        Shortcut(id: .selectFirst, title: "Select first", chord: Chord("↑"), scope: .list, bindsInMenu: false),
        Shortcut(id: .selectLast, title: "Select last", chord: Chord("↓"), scope: .list, bindsInMenu: false),
        Shortcut(id: .cardContext, title: "Collapse / expand", chord: Chord("←", []), scope: .list, alternates: ["→"], bindsInMenu: false),   // a focused disclosure or card's Context
        // List: host actions
        Shortcut(id: .permissions, title: "Permissions…", chord: Chord("P", [.option, .command]), scope: .list, menu: .host),
        Shortcut(id: .hostModels, title: "Defaults…", chord: Chord(",", [.option, .shift, .command]), scope: .list, menu: .host),
        Shortcut(id: .doctor, title: "Doctor", chord: Chord("D", [.shift, .command]), scope: .list, menu: .host),
        Shortcut(id: .reap, title: "Reap Finished Lanes", chord: Chord("⌫", [.option, .command]), scope: .list, menu: .host),
        Shortcut(id: .evacuate, title: "Evacuate…", chord: Chord("E", [.option, .command]), scope: .list, menu: .host),
        Shortcut(id: .removeHost, title: "Remove…", chord: nil, scope: .list, menu: .host, destructive: true, noKeyReason: "Infrequent removal; use Host menu or palette."),
        // Other panes, history and move rows
        Shortcut(id: .rowPrimary, title: "Open", chord: Chord("⏎", []), scope: .rows, bindsInMenu: false),   // attach · resume · retry · finish
        Shortcut(id: .paneAdopt, title: "Adopt pane", chord: Chord("⏎"), scope: .rows, bindsInMenu: false),
        Shortcut(id: .paneAdoptAs, title: "Adopt as orchestrator…", chord: Chord("⏎", [.shift, .command]), scope: .rows, bindsInMenu: false),
        Shortcut(id: .historyForget, title: "Forget session", chord: Chord("⌫"), scope: .rows, bindsInMenu: false, destructive: true),
        Shortcut(id: .moveBringBack, title: "Bring back…", chord: Chord("B", [.option, .command]), scope: .rows, bindsInMenu: false),
        Shortcut(id: .moveAnotherHost, title: "Another host…", chord: Chord("M", [.shift, .command]), scope: .rows, bindsInMenu: false),
        // Needs you
        Shortcut(id: .accept, title: "Accept", chord: Chord("⏎"), scope: .needsYou, menu: .needsYou, bindsInMenu: false),   // Unit › Send Message owns the menu equivalent
        Shortcut(id: .chooseOption, title: "Option 1–9", chord: Chord("1–9", []), scope: .needsYou, bindsInMenu: false),
        // Dialog cards: only while the conversation/card owns focus, never in the prompt editor.
        Shortcut(id: .dialogChoice, title: "Choose answer 1–9", chord: Chord("1–9", []), scope: .dialog, bindsInMenu: false),
        Shortcut(id: .dialogNext, title: "Next answer", chord: Chord("↓", []), scope: .dialog, bindsInMenu: false),
        Shortcut(id: .dialogPrevious, title: "Previous answer", chord: Chord("↑", []), scope: .dialog, bindsInMenu: false),
        Shortcut(id: .dialogConfirm, title: "Confirm answer", chord: Chord("⏎", []), scope: .dialog, bindsInMenu: false),
        Shortcut(id: .dialogComposer, title: "Focus composer / list", chord: Chord("⎋", []), scope: .dialog, bindsInMenu: false),
        // Terminal (handled by the terminal view while it is first responder)
        Shortcut(id: .terminalCopy, title: "Copy selection", chord: Chord("C"), scope: .terminal, bindsInMenu: false),
        Shortcut(id: .terminalPaste, title: "Paste", chord: Chord("V"), scope: .terminal, bindsInMenu: false),
        // Sheets, palette, Settings (handled where they live)
        Shortcut(id: .sheetCancel, title: "Cancel", chord: Chord("⎋", []), scope: .sheet, alternates: ["⌘."], bindsInMenu: false),
        Shortcut(id: .sheetPrimary, title: "Primary action", chord: Chord("⏎", []), scope: .sheet, alternates: ["⌘⏎"], bindsInMenu: false),
        Shortcut(id: .sheetSegment, title: "Segment", chord: Chord("1–\(ASegmentedLimit.max)"), scope: .sheet, bindsInMenu: false),
        Shortcut(id: .sheetCheckAgain, title: "Check again", chord: Chord("R"), scope: .sheet, bindsInMenu: false),
        Shortcut(id: .sheetFields, title: "Next field", chord: Chord("⇥", []), scope: .sheet, alternates: ["⇧⇥"], bindsInMenu: false),
        Shortcut(id: .sheetCopyReport, title: "Copy report", chord: Chord("C", [.option, .shift, .command]), scope: .sheet, bindsInMenu: false),   // ⇧⌘C belongs to the rows' Copy fix
        Shortcut(id: .paletteMove, title: "Move", chord: Chord("↓", []), scope: .palette, alternates: ["↑"], bindsInMenu: false),
        Shortcut(id: .paletteJump, title: "Jump", chord: Chord("↑"), scope: .palette, alternates: ["⌘↓"], bindsInMenu: false),
        Shortcut(id: .paletteRun, title: "Run", chord: Chord("⏎", []), scope: .palette, bindsInMenu: false),
        Shortcut(id: .paletteRunKeep, title: "Run and keep open", chord: Chord("⏎"), scope: .palette, bindsInMenu: false),
        Shortcut(id: .paletteClose, title: "Close", chord: Chord("⎋", []), scope: .palette, bindsInMenu: false),
        Shortcut(id: .settingsPane, title: "Pane", chord: Chord("1–\(SettingsView.panes.count)"), scope: .settings, bindsInMenu: false),
        Shortcut(id: .iconPicker, title: "Choose icon", chord: Chord("←", []), scope: .settings, alternates: ["→", "␣"], bindsInMenu: false),
        Shortcut(id: .runtimeSignIn, title: "Sign in", chord: nil, scope: .controls, noKeyReason: "Infrequent account action; use Tab and Space in setup or Settings → Hosts."),
        // System
        Shortcut(id: .fullScreen, title: "Enter Full Screen", chord: Chord("F", [.control, .command]), scope: .global, bindsInMenu: false, system: true),
        Shortcut(id: .minimize, title: "Minimize", chord: Chord("M"), scope: .global, bindsInMenu: false, system: true),
        Shortcut(id: .hide, title: "Hide Airship", chord: Chord("H"), scope: .global, bindsInMenu: false, system: true),
        Shortcut(id: .quit, title: "Quit Airship (hold)", chord: Chord("Q"), scope: .global, bindsInMenu: false, system: true),
        // View › Show/Hide Sidebar comes from SwiftUI's `SidebarCommands`. ⌘B stays with text editing (bold).
        Shortcut(id: .toggleSidebar, title: "Toggle Sidebar", chord: Chord("S", [.control, .command]), scope: .global, bindsInMenu: false, system: true),
    ]

    /// App navigation that deliberately crosses terminal focus. Everything else passes through.
    static let terminalAppActions: Set<ShortcutID> = [
        .palette, .shortcuts, .settings, .new, .newOrchestrator, .newLane, .newAgent, .addHost,
        .close, .closeWindow, .reconnect, .toggleTerminal, .chatMode, .toggleExplorer, .focusComposer,
        .historySearch, .focusList, .focusTerminal, .unitN, .hostN, .nextUnit, .previousUnit,
        .tour, .appearance, .fontBigger, .fontSmaller, .fontReset,
    ]
    static var composerReturn: Chord { Chord(find(.chatSend).alternates[0], []) }
    static let chatCommands: [ShortcutID] = [.interruptTurn, .chatSend, .chatLatest, .chatEarlier, .toolToggle, .copyLastReply, .sessionNext, .sessionPrevious]

    /// ⌘.: the system's Cancel. Sheets, the palette, toasts, armed confirms and the selection all treat it as ⎋.
    static let cancelChord = Chord(".")

    static func find(_ id: ShortcutID) -> Shortcut { all.first { $0.id == id }! }
    /// The key cap for tooltips and palette rows ("⌥⌘N"); nil when the action has no key.
    static func key(_ id: ShortcutID) -> String? { find(id).key }
    static func digitKey(_ id: ShortcutID, _ digit: Int) -> String? {
        guard let chord = find(id).chord, chord.digitRange?.contains(digit) == true else { return nil }
        return Chord(String(digit), chord.mods).description
    }
    /// Tooltip form: "Reconnect  ⌘R".
    static func help(_ label: String, _ id: ShortcutID) -> String { KeyCap.help(label, key(id)) }
    static func menu(_ menu: ShortcutMenu) -> [Shortcut] { all.filter { $0.menu == menu && !$0.reference } }
    static func scope(_ scope: ShortcutScope) -> [Shortcut] { all.filter { $0.scope == scope && !$0.reference } }

    /// Reserved by macOS or the system (§8.4): never bound by the app, not even list-only. ⌘. is the universal
    /// Cancel (dialogs, Terminal's interrupt, Xcode's stop) and only ever cancels here.
    static let reservedSystem: Set<Chord> = [
        Chord("."), Chord("␣"), Chord("␣", [.option, .command]), Chord("⇥"), Chord("`"), Chord("↑", .control), Chord("↓", .control), Chord("←", .control), Chord("→", .control),
        Chord("F", [.control, .command]), Chord("Q", [.control, .command]), Chord("D", [.control, .command]), Chord("␣", [.control, .command]),
        Chord("⎋", [.option, .command]), Chord("D", [.option, .command]), Chord("H", [.option, .command]), Chord("M", [.option, .command]),
        Chord("H"), Chord("M"), Chord("Q"), Chord("Q", [.shift, .command]), Chord("3", [.shift, .command]), Chord("4", [.shift, .command]), Chord("5", [.shift, .command]), Chord("6", [.shift, .command]),
        Chord("/", [.shift, .command]), Chord("8", [.option, .command]), Chord("I", [.option, .command]), Chord("T", [.option, .command]),
        Chord("S", [.control, .command]),
    ]
    /// Owned by text editing (§8.4): bound only in scopes the router gates on the first responder. ⌘B and ⌘U
    /// stay reserved although the app has no rich text; ⌘I does not (no Format menu), so Unit › Details can
    /// carry it, the conventional Get Info key.
    static let textEditing: Set<Chord> = [
        Chord("←"), Chord("→"), Chord("↑"), Chord("↓"), Chord("←", .option), Chord("→", .option), Chord("↑", .option), Chord("↓", .option), Chord("⌫", .option), Chord("⌫"),
        Chord("A", .control), Chord("E", .control), Chord("K", .control), Chord("N", .control), Chord("P", .control), Chord("B", .control), Chord("F", .control), Chord("D", .control),
        Chord("H", .control), Chord("T", .control), Chord("O", .control), Chord("Y", .control), Chord("L", .control), Chord("V", .control),
        Chord("A"), Chord("Z"), Chord("Z", [.shift, .command]), Chord("X"), Chord("C"), Chord("V"), Chord("E"), Chord("G"), Chord("J"), Chord("T", [.shift, .command]),
        Chord("C", [.option, .command]), Chord("V", [.option, .command]), Chord("V", [.option, .shift, .command]), Chord(";"), Chord(":", [.shift, .command]),
        Chord("B"), Chord("U"), Chord("←", [.shift, .command]), Chord("→", [.shift, .command]), Chord("↑", [.shift, .command]), Chord("↓", [.shift, .command]), Chord("⏎"), Chord("."),
    ]
}
