import SwiftUI
import AppKit

/// The headless preview harness (docs/spec/app.md §18). With `AIRSHIP_MOCK=1 AIRSHIP_PREVIEW=1` the app opens a
/// borderless window showing one screen, optionally snapshots it to `AIRSHIP_SNAPSHOT=<png>` and exits.
///
/// - `AIRSHIP_PREVIEW_SCREEN=<name>` picks a screen from `screens`; `AIRSHIP_PREVIEW_LIST=1` prints the names and exits.
/// - `AIRSHIP_SIZE=small|default|large` or `AIRSHIP_WIDTH` / `AIRSHIP_HEIGHT` set the window; sheets, Settings and pages take
///   their natural size, and sheets at `large` are staged over the main window the way the app presents them.
/// - `AIRSHIP_APPEARANCE=light|dark|system`, `AIRSHIP_SNAPSHOT_DELAY=<s>`, `AIRSHIP_KEYS=cmd+k,down,return`.
/// - The older switches (`AIRSHIP_TERM`, `AIRSHIP_PALETTE`, `AIRSHIP_PERMSHEET`, …) still map onto screens.
@MainActor enum PreviewWindow {
    static var window: NSWindow?
    static var ownsScopedKeys = false
    private static var pageContentSize: CGSize?
    static var reliabilityStages: [[String: Any]] = []

    enum Kind { case window, sheet(ASheetWidth), settings, page }
    enum Size: String { case small, standard = "default", large }

    struct Screen {
        let name: String
        let kind: Kind
        let note: String
        var settle: TimeInterval = 2
        var prepare: @MainActor (AirshipStore) async -> Void = { _ in }
        /// Key events played after the window is up (the `AIRSHIP_KEYS` syntax); the environment overrides it.
        var keys: String? = nil
        let make: @MainActor (AirshipStore) -> AnyView
    }

    static let screens: [Screen] = {
        @MainActor func unit(_ s: AirshipStore, _ name: String) -> (String, Unit)? { s.units.first { $0.1.name == name } ?? s.units.first }
        @MainActor func firstHost(_ s: AirshipStore) -> String { s.hosts.first ?? "studio" }
        @MainActor func openUnit(_ s: AirshipStore, _ name: String) {
            if let (h, u) = unit(s, name) {
                ShellState.shared.activate(RowID.unit(host: h, name: u.displayName).key, s, focusTerminal: false)
                // Existing composer/approval scenes model an operator who has taken over.
                if u.needsTakeover, let target = s.terminal { s.takenOver.insert(s.takeoverKey(target)) }
            }
        }
        @MainActor func clearUnits(_ s: AirshipStore) {
            for id in s.frames.keys {
                s.frames[id]?.units = []; s.frames[id]?.decisions = []; s.frames[id]?.moves = []; s.frames[id]?.other = []; s.frames[id]?.history = []
                s.frames[id]?.capacity?.used = 0; s.frames[id]?.capacity?.heavy_used = 0
            }
        }
        func sheet(_ v: some View) -> AnyView { AnyView(v) }
        /// A small synthetic project for the Explorer preview: under the throwaway HOME that render-all.sh sets
        /// (`CFFIXED_USER_HOME`), else under the temporary directory, never in a real home folder.
        func explorerTree() -> String {
            let env = ProcessInfo.processInfo.environment
            let base = env["CFFIXED_USER_HOME"] ?? (NSTemporaryDirectory() as NSString).appendingPathComponent("airship-explorer-preview")
            let project = (base as NSString).appendingPathComponent("src/example")
            let fm = FileManager.default
            for d in ["docs", "src/api", "src/web", "tests"] { try? fm.createDirectory(atPath: (project as NSString).appendingPathComponent(d), withIntermediateDirectories: true) }
            for f in ["README.md", "Makefile", "src/api/server.py", "src/api/routes.py", "src/web/app.tsx", "tests/test_api.py"] {
                let path = (project as NSString).appendingPathComponent(f)
                if !fm.fileExists(atPath: path) { fm.createFile(atPath: path, contents: Data()) }
            }
            try? fm.createDirectory(atPath: (base as NSString).appendingPathComponent("Documents"), withIntermediateDirectories: true)
            return (project as NSString).appendingPathComponent("src")
        }
        @MainActor func explorer(_ s: AirshipStore, terminal: Bool = false) {
            guard let (h, u) = unit(s, "planner") else { return }
            let dir = explorerTree()
            let units = s.frames[h]?.units?.map { x -> Unit in var x = x; if x.name == u.name { x.dir = dir }; return x }
            s.frames[h]?.units = units
            s.explorerOpen = true; openUnit(s, "planner")
            if let target = s.terminal { s.terminalModes[target.id] = terminal }
        }
        @MainActor func freshSession(_ s: AirshipStore, transcript: String = "transcript-empty") async {
            (s.cli as? MockCLI)?.useTranscriptFixture(transcript)
            guard let (h, u) = unit(s, "planner") else { return }
            let draft = SessionLaunch(CreateState(kind: "orchestrator", name: u.displayName, host: h, runtime: u.runtime ?? "claude", cwd: u.dir ?? "~/src/app"))
            let pair = await s.sessionRoster(h); draft.roster = pair.0; draft.defaults = pair.1
            let target = TermTarget(host: h, target: u.displayName, title: u.displayName)
            draft.target = target; s.sessions[target.id] = draft
            let freshUnits = s.frames[h]?.units?.map { item in
                var item = item; if item.displayName == u.displayName { item.activity = "idle"; item.last_message = nil }; return item
            }
            s.frames[h]?.units = freshUnits
            s.openTerminal(h, u.displayName)
            ShellState.shared.selection = .unit(host: h, name: u.displayName)
        }
        @MainActor func newDraft(_ s: AirshipStore) async {
            s.closeTerminal()
            let draft = SessionLaunch(CreateState(kind: "orchestrator", host: firstHost(s), runtime: "claude", cwd: "/workspace/project"))
            let pair = await s.sessionRoster(draft.state.host); draft.roster = pair.0; draft.defaults = pair.1
            s.pendingSession = draft
            ShellState.shared.selection = nil; ShellState.shared.terminalAutofocus = true
        }
        let folderScreens: [Screen] = ["local", "remote", "changed-host", "empty", "missing", "loading", "unreachable", "picker-cancelled"].map { state in
            Screen(name: "project-folder-" + state, kind: .window, note: "Synthetic project folder chooser: " + state, prepare: { s in
                await newDraft(s)
                let host = ["local", "picker-cancelled"].contains(state) ? "studio" : "box-a"
                s.pendingSession?.state.host = host
                s.pendingSession?.state.cwd = state == "missing" ? "~/Old project" : "~"
                s.pendingSession?.text = "Review the project without changing my draft."
                s.pendingSession?.projects = [ProjectFolder(name: "Example app", path: "/work/projects/example", repository: true)]
            }) { s in
                AnyView(RootView().environment(s).overlay(alignment: .topTrailing) {
                    if let draft = s.pendingSession {
                        ProjectPicker(host: draft.state.host, current: draft.state.cwd, projects: draft.projects, preview: state) { _, _ in }
                            .environment(s).stroked(P.borderStrong, radius: Radius.r3).padding(Space.x12)
                    }
                })
            }
        }
        let signInScreens: [Screen] = ["signed_out", "waiting", "signed_in", "failed", "expired", "cancelled"].map { phase in
            Screen(name: "sign-in-" + phase, kind: .page, note: "Per-host native account sign-in", prepare: { store in
                for runtime in ["claude", "codex"] {
                    if let url = store.fixtures?.appendingPathComponent("sign-in-" + runtime + "-" + phase + ".json"),
                       let data = try? Data(contentsOf: url), let envelope = try? JSONDecoder().decode(Envelope.self, from: data) {
                        store.runtimeSignIn(host: "box-a", runtime: runtime).snapshot = envelope.data(as: RuntimeSignInState.self)
                    }
                }
            }) { store in AnyView(RuntimeSignInPreview().environment(store)) }
        }
        let blockedScreens: [Screen] = ["login", "login-recovered", "trust", "bypass_confirm", "picker"].map { kind in
            Screen(name: "chat-block-" + kind, kind: .window, note: "Remote runtime recovery with terminal details collapsed", prepare: { s in
                let fixture = kind == "login-recovered" ? "login" : kind
                (s.cli as? MockCLI)?.useDialogFixture("dialog-" + fixture)
                if let index = s.frames["box-a"]?.units?.firstIndex(where: { $0.name == "test-queue" }) {
                    s.frames["box-a"]?.units?[index].blocked = Blocked(kind: fixture, text: "Not logged in · Run /login", fingerprint: "synthetic-" + fixture, since: Date().timeIntervalSince1970 - 85)
                    s.frames["box-a"]?.units?[index].activity = "needs_you"
                }
                let model = s.runtimeSignIn(host: "box-a", runtime: "claude")
                model.snapshot = RuntimeSignInState(runtime: "claude", installed: true, logged_in: true, state: "signed_in")
                if kind == "login-recovered" { model.completedAt = Date().timeIntervalSince1970 }
                openUnit(s, "test-queue")
            }) { s in AnyView(RootView().environment(s)) }
        }
        let commandScreens: [Screen] = ["empty", "filtered", "long", "terminal", "failure", "loading", "hint"].map { state in
            Screen(name: "chat-slash-" + state, kind: .window, note: "Synthetic composer commands: " + state, settle: state == "hint" ? 4 : 2, prepare: { s in
                await freshSession(s)
                (s.cli as? MockCLI)?.useTranscriptFixture("transcript-empty")
                s.commandPreview = state
                s.chat.draft = ["filtered", "hint"].contains(state) ? "/rvch" : state == "terminal" ? "/model" : "/"
            }, keys: state == "hint" ? "cmd+shift+l,return" : nil) { s in AnyView(RootView().environment(s)) }
        }
        let chatWorkScreens: [Screen] = ["draft-a", "draft-b", "interrupt-working", "interrupt-landed", "interrupt-failed", "queue-1", "queue-3", "queue-many"].map { state in
            Screen(name: "chat-" + state, kind: .window, note: "Synthetic conversation draft, interrupt and queue: " + state, settle: 4, prepare: { s in
                openUnit(s, "planner")
                (s.cli as? MockCLI)?.useTranscriptFixture("transcript-working")
                if state.hasPrefix("draft") {
                    s.chat.draft = "/review-changes docs/"
                    s.chat.composerCommands.dismissed = s.chat.draft; s.chat.persistDraft()
                    openUnit(s, "build-auth"); s.chat.draft = "Check the retry tests before changing the implementation."
                    if state == "draft-a" { openUnit(s, "planner") }
                } else if state.hasPrefix("queue") {
                    let count = state == "queue-1" ? 1 : state == "queue-3" ? 3 : 20
                    s.chat.queueOverride = MessageQueue(revision: 4, messages: (1...count).map {
                        QueuedMessage(id: "queued-\($0)", text: ["Run the retry tests and summarize any failures.", "Check the cancellation path before making more changes.", "Keep the public interface stable; update the documentation."][($0 - 1) % 3], status: "pending", created: Date().timeIntervalSince1970)
                    })
                    s.chat.draft = "Then review the remaining changes."
                } else if state == "interrupt-landed" {
                    if let t = s.terminal, let i = s.frames[t.host]?.units?.firstIndex(where: { $0.displayName == t.target }) { s.frames[t.host]?.units?[i].activity = "idle" }
                    s.chat.interruptNotice = "Turn interrupted"
                } else if state == "interrupt-failed" {
                    let failure = Envelope.local("interrupt_timeout", "The unit is still working", hint: "Open Terminal to check the current turn, then retry Interrupt.")
                    s.chat.interruptFailure = failure
                    (s.cli as? MockCLI)?.useChatResponse("interrupt", failure)
                }
            }) { s in AnyView(RootView().environment(s)) }
        }
        let attachmentScreens: [Screen] = ["empty", "file", "many", "failed", "unsupported", "queued", "uploading", "sent", "range"].map { state in
            Screen(name: "chat-attach-" + state, kind: .window, note: "Synthetic attachment composer: " + state, settle: 3, prepare: { s in
                openUnit(s, "planner")
                (s.cli as? MockCLI)?.useTranscriptFixture("transcript-working")
                let image = NSImage(size: NSSize(width: 40, height: 40))
                image.lockFocus()
                NSColor.systemBlue.setFill(); NSRect(x: 0, y: 0, width: 40, height: 40).fill()
                NSColor.white.setFill(); NSBezierPath(roundedRect: NSRect(x: 8, y: 9, width: 24, height: 22), xRadius: 3, yRadius: 3).fill()
                image.unlockFocus()
                let file = DraftAttachment(path: "/example/notes.md", name: "notes.md", size: 2418, kind: "file")
                let photo = DraftAttachment(path: "/example/layout.png", name: "layout.png", size: 148320, kind: "image", thumbnail: image.tiffRepresentation)
                if state != "empty" {
                    s.chat.draft = "Compare these files and explain the layout issue."
                    s.chat.draftAttachments = [file]
                }
                if ["many", "unsupported", "uploading", "queued"].contains(state) {
                    s.chat.draftAttachments = [file, DraftAttachment(path: "/example/retry-tests.py", name: "retry-tests.py", size: 6140, kind: "file"), photo]
                }
                if state == "range" { s.chat.draftAttachments[0].lineStart = 12; s.chat.draftAttachments[0].lineEnd = 28 }
                if state == "uploading" { s.chat.sending = true }
                if state == "failed", let target = s.terminal {
                    s.chat.sendFailure = .local("attachment_upload_failed", "Attachment upload failed", hint: "Check the host connection and retry Send. Your message and files are kept.")
                    s.chat.failedSendCommand = ["send", target.target, "--text", s.chat.draft, "--attach", file.path, "--queue"]
                }
                if state == "unsupported", let t = s.terminal, let i = s.frames[t.host]?.units?.firstIndex(where: { $0.displayName == t.target }) {
                    s.frames[t.host]?.units?[i].attachment_support = AttachmentSupport(files: true, images: false, delivery: "host_reference")
                    s.chat.attachmentFailure = .local("attachment_images_unsupported", "This runtime cannot read image attachments", hint: "Remove the image or select a runtime with image-reference support.")
                    s.chat.attachmentCommand = ["help", "send"]
                }
                if state == "queued" {
                    s.chat.queueOverride = MessageQueue(revision: 2, messages: [QueuedMessage(attachments: [file.descriptor, photo.descriptor], id: "attachment-queue", text: s.chat.draft, status: "pending", created: 10000)])
                    s.chat.draftAttachments = []; s.chat.draft = ""
                }
            }) { s in AnyView(AttachmentPreviewRoot(sent: state == "sent").environment(s)) }
        }
        let findScreens: [Screen] = ["zero", "one", "many", "earlier", "loading", "error"].map { state in
            Screen(name: "chat-find-" + state, kind: .window, note: "Synthetic conversation find: " + state, prepare: { s in
                openUnit(s, "build-auth")
                s.findPreview = state
                // Matching previews follow the real find navigation; only zero matches need a reading anchor.
                s.chatPreviewAnchor = state == "zero" ? "event-111" : nil
            }) { s in AnyView(RootView().environment(s)) }
        }
        let searchScreens: [Screen] = ["results", "empty", "loading", "error", "indexing"].map { state in
            Screen(name: "history-search-" + state, kind: .sheet(.wide), note: "Synthetic cross-conversation search: " + state, prepare: { s in
                s.historySearch.query = "retry"
                if state == "loading" { s.historySearch.loading = true }
                else {
                    (s.cli as? MockCLI)?.useSearchFixture(state == "results" ? "search" : "search-" + state)
                    await s.historySearch.run(store: s)
                }
            }) { s in AnyView(HistorySearchSheet(search: s.historySearch).environment(s)) }
        }
        let programmaticScreens: [Screen] = ["tree", "command", "finished", "running", "takeover", "unavailable"].map { state in
            Screen(name: "programmatic-" + state, kind: .window, note: "Synthetic programmatic session " + state, prepare: { s in
                let response = await s.cli.run(["programmatic-tree"], host: nil)
                let host = firstHost(s)
                s.frames[host]?.units = response.data?["units"]?.decode([Unit].self)
                ShellState.shared.expandedParents = state == "tree" ? [host + ":coordinator", host + ":worker"] : []
                let name = state == "command" ? "command" : state == "finished" ? "finished" : state == "tree" ? "coordinator" : "worker"
                if state == "unavailable" {
                    (s.cli as? MockCLI)?.useChatResponse("transcript", .success(.object(["events": .array([]), "reason": .string("transcript_missing")])))
                }
                if let (h, u) = unit(s, name) {
                    ShellState.shared.activate(RowID.unit(host: h, name: u.displayName).key, s, focusTerminal: false)
                }
                if state == "takeover", let target = s.terminal { s.takenOver.insert(s.takeoverKey(target)) }
            }) { s in AnyView(RootView().environment(s)) }
        }
        let staticScreens: [Screen] = [
            Screen(name: "chat-find-context", kind: .window, note: "Read-only historical anchor with native message formatting", prepare: { s in
                s.chat.find.query = "retry"
                s.openHistoryHit(HistoryHit(host: "studio", unit: "build-auth", session_id: "synthetic-session", event_id: "event-115", ts: nil, snippet: "Updated the retry boundary."))
                if let i = s.frames["studio"]?.units?.firstIndex(where: { $0.displayName == "build-auth" }) { s.frames["studio"]?.units?[i].activity = "working" }
                s.chat.draft = "Keep the live conversation draft."
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "sidebar-narrow", kind: .window, note: "Long remote unit names, selected Chat and Explorer at narrow width", prepare: { s in
                let dir = explorerTree()
                for host in s.hosts {
                    let names = Dictionary(uniqueKeysWithValues: (s.frames[host]?.units ?? []).map { ($0.displayName, $0.displayName + "-long-session-name-validation") })
                    let renamed = s.frames[host]?.units?.map { item in
                        var item = item; item.name = names[item.displayName]; item.parent = item.parent.flatMap { names[$0] }; item.dir = dir; return item
                    }
                    s.frames[host]?.units = renamed
                }
                if let u = s.frames["box-a"]?.units?.first {
                    ShellState.shared.activate(RowID.unit(host: "box-a", name: u.displayName).key, s, focusTerminal: false)
                }
                s.explorerOpen = true
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "chat-long", kind: .window, note: "Long mixed conversation, compact tools and composer", prepare: { s in openUnit(s, "build-auth") }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "chat-diff", kind: .window, note: "Expanded edit with unified diff", prepare: { s in s.chatPreviewExpanded = true; s.chatPreviewAnchor = "event-116"; openUnit(s, "build-auth") }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "chat-browsing", kind: .window, note: "History held in place with pending messages and Jump to latest", prepare: { s in s.chatPreviewAnchor = "event-114"; openUnit(s, "build-auth") }) { s in
                AnyView(ChatBrowsingPreview().environment(s))
            },
            Screen(name: "chat-dialog", kind: .window, note: "Inline permission card above the composer", prepare: { s in openUnit(s, "review-api") }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "chat-dialog-many", kind: .window, note: "Nine choices; scroll the approval without moving the composer", prepare: { s in (s.cli as? MockCLI)?.useDialogFixture("dialog-many"); openUnit(s, "review-api") }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "chat-dialog-terminal", kind: .window, note: "Trust requires Terminal; no answer rows", prepare: { s in (s.cli as? MockCLI)?.useDialogFixture("dialog-terminal"); openUnit(s, "review-api") }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "chat-error", kind: .window, note: "Inline connection failure, command copy and retry", prepare: { s in (s.cli as? MockCLI)?.useTranscriptFixture("transcript-error"); openUnit(s, "build-auth") }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "chat-working", kind: .window, note: "Conversation with subtle activity and Stop", prepare: { s in openUnit(s, "planner"); (s.cli as? MockCLI)?.useTranscriptFixture("transcript-working"); s.chat.draft = "Summarize the retry change and the remaining tradeoffs." }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "chat-empty", kind: .window, note: "Empty fresh session with prompt and chips", prepare: { s in await freshSession(s); (s.cli as? MockCLI)?.useTranscriptFixture("transcript-empty") }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "chat-terminal", kind: .window, note: "Terminal mode, existing Ghostty attachment", prepare: { s in openUnit(s, "planner"); if let t = s.terminal { s.terminalModes[t.id] = true } }) { s in AnyView(RootView().environment(s)) },
            // Main window: the sidebar and the detail its selection drives
            Screen(name: "main", kind: .window, note: "Needs You: the inbox of decisions and dialogs beside the sidebar") { s in AnyView(RootView().environment(s)) },
            Screen(name: "decisions", kind: .window, note: "Needs You with the second decision selected (⌥⌘J): its card answers ⌘⏎ and the digits", prepare: { s in
                if let id = s.decisions.dropFirst().first?.1.id { ShellState.shared.selection = .decision(id: id) }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "decision-unknown", kind: .window, note: "Unknown delivery stays visible until the operator checks Terminal", prepare: { s in
                guard let host = s.hosts.first, var d = s.frames[host]?.decisions?.first else { return }
                d.status = "delivery_unknown"; d.answer = "Proceed once"
                s.frames[host]?.decisions = [d]
                ShellState.shared.selection = .decision(id: d.id ?? "")
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "decision-confirming", kind: .window, note: "An attempted answer waits for confirmation with answering disabled", prepare: { s in
                guard let host = s.hosts.first, var d = s.frames[host]?.decisions?.first else { return }
                d.status = "delivery_unknown"; d.answer = "Proceed once"; d.delivery_pending = true
                s.frames[host]?.decisions = [d]
                ShellState.shared.selection = .decision(id: d.id ?? "")
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "main-numbers", kind: .window, note: "⌘ held: number caps on the first nine units", prepare: { $0.showNumbers = true }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "main-stale", kind: .window, note: "status feed down: Reconnecting… in the sidebar, rows keep their last state", prepare: { $0.feedUp = false }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "main-evacuate", kind: .window, note: "the evacuate offer above the inbox", prepare: { $0.evacuateOffer = "Battery at 15% or less" }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "main-drag", kind: .window, note: "a unit being dragged; the other hosts show what dropping would do", prepare: { s in
                if let (h, u) = unit(s, "build-auth") { s.beginDrag(MoveSource(host: h, name: u.displayName)) }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "search", kind: .window, note: "the sidebar search (⌘F) narrowing rows, items and moves", prepare: { _ in ShellState.shared.filterText = "build" }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "main-selected", kind: .window, note: "↓ ↓ through the router: the second unit selected and its terminal showing", settle: 3.5, keys: "down,down") { s in AnyView(RootView().environment(s)) },
            Screen(name: "moves", kind: .window, note: "the Moves table: stuck moves first, with their actions", prepare: { s in
                ShellState.shared.page = .moves; ShellState.shared.panel.id = RowID.page(.moves).key
                for host in s.frames.keys {
                    guard let moves = s.frames[host]?.moves, let index = moves.firstIndex(where: { $0.state == "rolled_back" }) else { continue }
                    var legacy = moves[index]
                    legacy.id = "legacy-move"; legacy.unit = "legacy-session"
                    s.frames[host]?.moves?[index].unit_id = "original-move-unit"
                    s.frames[host]?.moves?.append(legacy)
                }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "history", kind: .window, note: "History: closed units on every host", prepare: { _ in ShellState.shared.page = .history; ShellState.shared.panel.id = RowID.page(.history).key }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "empty", kind: .window, note: "initialized, nothing running", prepare: { clearUnits($0) }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "moves-empty", kind: .window, note: "Moves with no records", prepare: { s in
                for id in s.frames.keys { s.frames[id]?.moves = [] }
                ShellState.shared.page = .moves; ShellState.shared.panel.id = RowID.page(.moves).key
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "history-empty", kind: .window, note: "History with no records", prepare: { s in
                for id in s.frames.keys { s.frames[id]?.history = [] }
                ShellState.shared.page = .history; ShellState.shared.panel.id = RowID.page(.history).key
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "search-empty", kind: .window, note: "No matching sidebar or detail items", prepare: { _ in
                ShellState.shared.filterText = "qzx-no-matches"
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "all-clear", kind: .window, note: "units running, nothing needs you", prepare: { s in
                for id in s.frames.keys {
                    s.frames[id]?.decisions = []
                    let units = s.frames[id]?.units?.map { u -> Unit in var u = u; u.blocked = nil; return u }
                    s.frames[id]?.units = units
                    let other = s.frames[id]?.other?.map { p -> OtherPane in var p = p; p.blocked = nil; return p }
                    s.frames[id]?.other = other
                }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "stop-toast", kind: .window, note: "Stopped unit with Restart undo", prepare: { s in
                openUnit(s, "planner")
                if let (h, u) = unit(s, "planner") {
                    await UnitActions.run(h, u, s, closing: false)
                    if let i = s.frames[h]?.units?.firstIndex(where: { $0.name == u.name }) { s.frames[h]?.units?[i].activity = "stopped" }
                }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "close-toast", kind: .window, note: "Archived unit with Bring back undo", prepare: { s in
                openUnit(s, "planner")
                if let (h, u) = unit(s, "planner") {
                    await UnitActions.run(h, u, s, closing: true)
                    s.frames[h]?.units?.removeAll { $0.name == u.name }
                }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "palette-stop", kind: .window, note: "Stop palette rows with visible catalog caps", prepare: { s in openUnit(s, "planner"); s.paletteQuery = "stop"; s.paletteOpen = true }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "unit-menu", kind: .window, note: "Unit actions with visible Stop and Close shortcuts", prepare: { s in openUnit(s, "planner") }) { s in
                AnyView(RootView().environment(s).overlay(alignment: .topTrailing) {
                    if let t = s.terminal, let (_, u) = unit(s, "planner") {
                        AMenu(items: ChatUnitMenu.items(t, u, s, details: {})).frame(width: 300)
                            .clipShape(RoundedRectangle(cornerRadius: Radius.r3)).stroked(P.border, radius: Radius.r3)
                            .padding(.trailing, 100).padding(.top, 8)
                    }
                })
            },
            Screen(name: "toast", kind: .window, note: "a success toast", prepare: { $0.toast = Toast(message: "Restarted planner", error: false) }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "toast-error", kind: .window, note: "an error toast with hint and command", prepare: { s in
                s.toast = Toast(message: "Move failed at verify", hint: "Destination unreachable. Still on box-a, work intact.", command: "airship move resume mv-frozen", error: true, retry: {}, retryLabel: "Retry")
            }) { s in AnyView(RootView().environment(s)) },
            // Setup / onboarding (the first-run states of app.md §4)
            Screen(name: "setup-location", kind: .window, note: "app needs to move to Applications", prepare: { s in setenv("AIRSHIP_SETUP", "app", 1); s.onboarding = 4 }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "setup-cli", kind: .window, note: "CLI not installed", prepare: { $0.onboarding = 1 }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "setup-update", kind: .window, note: "CLI too old", prepare: { $0.onboarding = 2 }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "setup-tmux", kind: .window, note: "tmux missing or too old", prepare: { $0.onboarding = 3 }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "setup-init", kind: .window, note: "init pending", prepare: { $0.onboarding = 4 }) { s in AnyView(RootView().environment(s)) },
            // Terminal
            Screen(name: "other-terminals", kind: .window, note: "unmanaged remote terminals: idle shell, working agent and waiting runtime", prepare: { s in
                ShellState.shared.openPanes.insert("box-a")
                ShellState.shared.activate(RowID.pane(host: "box-a", ref: "default:%0").key, s, focusTerminal: false)
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "terminal", kind: .window, note: "a unit selected: its terminal fills the detail, its actions in the toolbar", settle: 3.5, prepare: { s in openUnit(s, "planner"); if let t = s.terminal { s.terminalModes[t.id] = true } }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "terminal-explorer", kind: .window, note: "the Explorer (⇧⌘E) inspector open on the unit's folder", settle: 3.5, prepare: { s in
                explorer(s, terminal: true)
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "chat-explorer", kind: .window, note: "Matching source lists beside Chat with attachment chips", prepare: { s in
                explorer(s); s.chat.draft = "Review this design."
                s.chat.draftAttachments = [DraftAttachment(path: "/example/docs/design.md", name: "design.md", size: 2418, kind: "file")]
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "explorer-drop", kind: .window, note: "File drop highlight across the conversation and composer", prepare: { s in
                explorer(s); s.fileDropHover = s.terminal?.id
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "explorer-upload", kind: .window, note: "Inline remote upload progress; synthetic, no transport", prepare: { s in
                explorer(s)
                if let t = s.terminal { s.fileTransfers[t.id] = FileTransfer(message: "Uploading 2 items to box-a…", busy: true) }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "explorer-failure", kind: .window, note: "Inline upload failure, remedy and copyable command", prepare: { s in
                explorer(s)
                if let t = s.terminal { s.fileTransfers[t.id] = FileTransfer(message: "Host unavailable", hint: "Reconnect the host, then drop the files again.", command: "airship upload /example/docs /example/src --host box-a --json", failed: true) }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "explorer-recovery", kind: .window, note: "Earlier uploads retain separate copyable paths after a later upload fails", prepare: { s in
                explorer(s)
                if let t = s.terminal {
                    s.fileTransfers[t.id] = FileTransfer(message: "Upload failed", hint: "Completed uploads remain available below.", command: "airship upload /example/notes.md --host box-a --json", failed: true, readyBatches: [
                        ReadyFileBatch(id: "original-projection", title: t.title, paths: ["/uploads/design.md", "/uploads/source.swift"]),
                        ReadyFileBatch(id: "next-projection", title: t.title, paths: ["/uploads/notes.md"])
                    ])
                }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "sidebar-hidden", kind: .window, note: "the terminal with the sidebar hidden (⌃⌘S)", settle: 3.5, prepare: { s in
                ShellState.shared.columns = .detailOnly
                openUnit(s, "planner")
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "terminal-ended", kind: .window, note: "the terminal after attach ended", settle: 3.5, prepare: { s in openUnit(s, "planner"); s.termEnded = true }) { s in AnyView(RootView().environment(s)) },
            // Palette
            Screen(name: "palette", kind: .window, note: "⌘K with an empty query", prepare: { $0.paletteOpen = true }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "palette-query", kind: .window, note: "⌘K ranking a query", prepare: { $0.paletteQuery = "plan"; $0.paletteOpen = true }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "palette-empty", kind: .window, note: "⌘K with no matches", prepare: { $0.paletteQuery = "qzx"; $0.paletteOpen = true }) { s in AnyView(RootView().environment(s)) },
            // Sheets
            Screen(name: "shortcuts-chat", kind: .sheet(.wide), note: "Conversation keyboard reference") { s in sheet(ShortcutsSheet(initialFilter: "conversation").environment(s)) },
            Screen(name: "palette-chat", kind: .window, note: "Conversation commands and catalog caps", prepare: { s in openUnit(s, "build-auth"); s.paletteQuery = "conversation"; s.paletteOpen = true }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "shortcuts", kind: .sheet(.wide), note: "⌘/ keyboard reference and the status legend") { s in sheet(ShortcutsSheet().environment(s)) },
            Screen(name: "permissions", kind: .sheet(.standard), note: "Permissions for a host on Asks first") { s in let h = firstHost(s); return sheet(PermissionsSheet(host: h, mode: s.permissions(h)?.mode).environment(s)) },
            Screen(name: "permissions-unattended", kind: .sheet(.standard), note: "Permissions for a Full Access host") { s in let h = s.hosts.first { s.permissions($0)?.mode == "unattended" } ?? firstHost(s); return sheet(PermissionsSheet(host: h, mode: s.permissions(h)?.mode).environment(s)) },
            Screen(name: "models-unit", kind: .sheet(.narrow), note: "Model & context for one unit") { s in let (h, u) = unit(s, "planner") ?? (firstHost(s), Unit()); return sheet(ModelPickers(host: h, unit: u).environment(s)) },
            Screen(name: "session-fresh", kind: .window, note: "Fresh orchestrator, expanded chips and native prompt", settle: 3.5, prepare: { s in await newDraft(s) }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "session-reliability-reply", kind: .window, note: "Synthetic first Send through native transcript", settle: 6) { s in AnyView(SessionReliabilityPreview(outcome: "reply").environment(s)) },
            Screen(name: "session-reliability-failure", kind: .window, note: "Synthetic failed first launch preserves the composer", settle: 6) { s in AnyView(SessionReliabilityPreview(outcome: "failure").environment(s)) },
            Screen(name: "session-reliability-retry", kind: .window, note: "Synthetic explicit launch retry reaches one reply", settle: 6) { s in AnyView(SessionReliabilityPreview(outcome: "retry").environment(s)) },
            Screen(name: "session-popover", kind: .window, note: "Fresh session with runtime chooser open", settle: 3.5, prepare: { s in
                await newDraft(s); s.pendingSession?.previewPopover = true
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "session-running", kind: .window, note: "Codex session underway, collapsed session bar", settle: 3.5, prepare: { s in
                await freshSession(s); if let t = s.terminal { s.sessions[t.id]?.state.runtime = "codex"; s.sessions[t.id]?.markSubmitted() }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "session-failure", kind: .window, note: "Inline no capacity failure and alternate host/runtime retries", prepare: { s in
                await newDraft(s)
                if let draft = s.pendingSession {
                    draft.text = "Review the project and suggest the next change."
                    draft.command = draft.state.argv()
                    draft.failure = .local("no_capacity", "\(draft.state.host): all 4 slots are in use",
                                           hint: "each running session takes a slot, idle or not: raise the limit with `airship host set \(draft.state.host) --slots 8`, stop an idle unit, or try --host auto")
                }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "session-draft-starting", kind: .window, note: "First message retained during start", prepare: { s in
                await newDraft(s); s.pendingSession?.pendingText = "Review the project."; s.pendingSession?.busy = true
                s.pendingSession?.message = "Starting session…"
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "session-draft-awaiting", kind: .window, note: "First send awaiting native transcript", prepare: { s in
                await freshSession(s, transcript: "transcript-awaiting")
                if let t = s.terminal { s.sessions[t.id]?.markSubmitted(); s.chat.inputs = [ConversationInput(text: "Review the project.", command: ["send", t.target, "--text", "Review the project.", "--queue"], phase: .queued)] }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "session-draft-unknown", kind: .window, note: "Unknown input with a separately editable next draft", prepare: { s in
                await freshSession(s, transcript: "transcript-awaiting")
                if let target = s.terminal {
                    var failure = Envelope.local("not_submitted", "Input was attempted; its native receipt is unconfirmed", hint: "Check the original operation before retrying.")
                    failure.error?.details = .object(["operation_id": .string("synthetic-operation"), "inspect": .string("airship operation show synthetic-operation")])
                    s.chat.inputs = [ConversationInput(text: "Review the project and suggest the next change.", command: ["send", target.target, "--queue"], operationID: "synthetic-operation", phase: .unknown, failure: failure)]
                    s.chat.sendFailure = failure
                    s.chat.draft = "Next draft remains editable while delivery is checked."
                    s.sessions[target.id]?.markSubmitted()
                }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "session-draft-placed", kind: .window, note: "Native composer placement remains distinct from submission", prepare: { s in
                await freshSession(s, transcript: "transcript-awaiting")
                if let target = s.terminal {
                    s.chat.inputs = [ConversationInput(text: "Review this change.", command: ["send", target.target, "--draft"], messageID: "synthetic-placement", phase: .drafted)]
                    s.chat.queueOverride = MessageQueue(revision: 1, messages: [QueuedMessage(id: "synthetic-placement", text: "Review this change.", status: "delivered", draft: true)])
                    s.chat.draft = "Next draft remains editable."
                    s.sessions[target.id]?.markSubmitted()
                }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "session-configuration-locked", kind: .window, note: "Launched configuration preserves its original session", prepare: { s in
                let host = "box-a", name = "test-queue"
                s.openTerminal(host, name)
                if let target = s.terminal { s.ensureSession(target) }
                if let session = s.sessions[host + "|" + name] {
                    session.submitted = false; session.expanded = true
                    session.failure = .local("session_configuration_locked", "Started sessions keep their launch settings", hint: "Use New conversation for different settings. The original session and its draft are preserved; Stop remains available in session controls.")
                    session.command = ["help", "start"]
                    session.retryState = session.state; session.retryState?.cwd = "/workspace/changed"
                }
                s.chat.draft = "Keep this draft in the original session."
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "session-draft-cleared", kind: .window, note: "Previous conversation input retained after a verified clear", prepare: { s in
                await freshSession(s, transcript: "transcript-awaiting")
                if let target = s.terminal, var current = s.unitForDisplay(target) {
                    current.unit_id = "synthetic-unit"; current.launch_id = "synthetic-launch"; current.conversation_revision = 1
                    current.session_id = "synthetic-cleared"
                    current.queue = MessageQueue(revision: 3, messages: [QueuedMessage(error: CLIError(code: "busy", message: "Input belongs to the previous conversation and remains preserved."), id: "synthetic-pending", text: "Review the original conversation notes.", status: "pending", conversation_revision: 0)])
                    let projectedUnits = s.frames[target.host]?.units?.map { $0.displayName == target.target ? current : $0 }
                    s.frames[target.host]?.units = projectedUnits
                    s.openTerminal(target.host, target.target)
                    var failure = Envelope.local("operation_outcome_unknown", "Earlier input acceptance is still unconfirmed", hint: "Inspect the original operation. Clearing the conversation does not retry it.")
                    failure.error?.details = .object(["operation_id": .string("synthetic-operation")])
                    s.chat.inputs = [ConversationInput(text: "Check the original plan before making changes.", command: ["send", "synthetic-unit", "--conversation-revision", "0", "--queue"], operationID: "synthetic-operation", unitID: "synthetic-unit", launchID: "synthetic-launch", conversationRevision: 0, phase: .unknown, failure: failure)]
                    s.chat.sendFailure = failure; s.chat.draft = "A separate draft for the current conversation."
                    s.sessions[target.id]?.markSubmitted()
                }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "conversation-saved-drafts", kind: .sheet(.wide), note: "Explicit recovery of local unsent text and attachments", prepare: { s in
                await freshSession(s)
                let originalHost = s.terminal?.host
                s.chat.draft = "Keep the exact unsent notes after moving the conversation.\n\tReview the attached section.  "
                s.chat.draftAttachments = [DraftAttachment(path: "/synthetic/notes.md", name: "notes.md", size: 2048, kind: "file", lineStart: 2, lineEnd: 5)]
                if let (host, destination) = s.units.first(where: { $0.0 != originalHost && $0.1.runtime != nil }) {
                    s.openTerminal(host, destination.displayName)
                    if let target = s.terminal { s.takenOver.insert(s.takeoverKey(target)) }
                } else { s.closeTerminal() }
            }) { s in AnyView(SavedDraftsSheet().environment(s)) },
            Screen(name: "session-draft-palette", kind: .window, note: "Searchable draft chip values", prepare: { s in
                await newDraft(s); s.paletteQuery = "host:"; s.paletteOpen = true
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "session-lane", kind: .window, note: "Lane draft composer with optional framework role and reference", prepare: { s in
                let draft = SessionLaunch(CreateState(kind: "lane", host: firstHost(s)))
                draft.state.role = s.framework.laneRoles.first?.name ?? ""; draft.laneOpen = true; s.pendingSession = draft
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "host-approval", kind: .page, note: "Machine proposal with health checks") { s in AnyView(DecisionCard(host: "studio", decision: HostSetupPreview.currentDecision, current: true).padding(20).environment(s)) },
            Screen(name: "chat-host-approval", kind: .window, note: "Machine proposal in its setup conversation", prepare: { s in
                let host = firstHost(s)
                var d = HostSetupPreview.decision; d.host = host; d.created = Date().timeIntervalSince1970 - 60
                d.asker?.unit = unit(s, "planner")?.1.displayName
                s.frames[host]?.decisions = [d]
                openUnit(s, "planner")
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "add-host-codex", kind: .sheet(.standard), note: "Machine setup: codex") { s in sheet(AddHostSheet(previewState: "codex").environment(s)) },
            Screen(name: "add-host-manual", kind: .sheet(.standard), note: "Machine setup: manual") { s in sheet(AddHostSheet(previewState: "manual").environment(s)) },
            Screen(name: "add-host-copied", kind: .sheet(.standard), note: "Machine setup: copied") { s in sheet(AddHostSheet(previewState: "copied").environment(s)) },
            Screen(name: "add-host-working", kind: .sheet(.standard), note: "Machine setup: working") { s in sheet(AddHostSheet(previewState: "working").environment(s)) },
            Screen(name: "add-host-error", kind: .sheet(.standard), note: "Machine setup: error") { s in sheet(AddHostSheet(previewState: "error").environment(s)) },
            Screen(name: "add-host-health", kind: .sheet(.standard), note: "Machine setup: health") { s in sheet(AddHostSheet(previewState: "health").environment(s)) },
            Screen(name: "add-host", kind: .sheet(.standard), note: "Add a machine") { s in sheet(AddHostSheet().environment(s)) },
            Screen(name: "move-preflight", kind: .sheet(.wide), note: "Move sheet with the preflight report") { s in
                let (h, u) = unit(s, "build-auth") ?? (firstHost(s), Unit())
                let to = s.hosts.first { $0 != h } ?? h
                return sheet(MoveSheet(pending: PendingMove(source: MoveSource(host: h, name: u.displayName), to: to)).environment(s))
            },
            Screen(name: "move-folder", kind: .sheet(.wide), note: "Move into a new destination folder", prepare: { s in
                (s.cli as? MockCLI)?.useChatResponse("move", .success(.object(["verdict": .string("ok"), "plan": .object(["workspace": .object(["lands_at": .string("/workspace/Airship/new checkout"), "missing": .bool(true), "explicit": .bool(true)])]), "checks": .array([.object(["id": .string("dest.path"), "level": .string("info"), "title": .string("New folder will be created during prepare")])])])))
            }) { s in
                let (h, u) = unit(s, "build-auth") ?? (firstHost(s), Unit(name: "build-auth"))
                let to = s.hosts.first(where: { $0 != h }) ?? "box-a"
                return sheet(MoveSheet(pending: PendingMove(source: MoveSource(host: h, name: u.displayName), to: to), workspace: "~/Airship/new checkout").environment(s))
            },
            Screen(name: "move-folder-taken", kind: .sheet(.wide), note: "Move folder recovery stays in the sheet", prepare: { s in
                (s.cli as? MockCLI)?.useChatResponse("move", .success(.object(["verdict": .string("fail"), "checks": .array([.object(["id": .string("dest.path"), "level": .string("fail"), "title": .string("Destination folder is not empty"), "remedy": .string("Choose a new empty folder or use the managed checkout"), "leavable": .bool(false)])])])))
            }) { s in
                let (h, u) = unit(s, "build-auth") ?? (firstHost(s), Unit(name: "build-auth"))
                let to = s.hosts.first(where: { $0 != h }) ?? "box-a"
                return sheet(MoveSheet(pending: PendingMove(source: MoveSource(host: h, name: u.displayName), to: to), workspace: "~/project").environment(s))
            },
            Screen(name: "move-progress", kind: .sheet(.wide), note: "Move details while a move runs") { s in sheet(MoveDetailView(id: "mv-example").environment(s)) },
            Screen(name: "move-failure", kind: .sheet(.wide), note: "Move details of a frozen move") { s in sheet(MoveDetailView(id: "mv-frozen").environment(s)) },
            Screen(name: "evacuate", kind: .sheet(.standard), note: "Evacuate this Mac") { s in sheet(EvacuateSheet(host: firstHost(s)).environment(s)) },
            Screen(name: "send", kind: .sheet(.narrow), note: "Send a message to a unit") { s in let (h, u) = unit(s, "planner") ?? (firstHost(s), Unit()); return sheet(UnitTextSheet(host: h, unit: u, rename: false).environment(s)) },
            Screen(name: "send-unknown", kind: .sheet(.narrow), note: "Unknown sheet input preserves original inspection and an independent next draft", prepare: { s in
                guard let (h, u) = unit(s, "planner") else { return }
                s.openTerminal(h, u.displayName)
                guard let target = s.terminal else { return }
                let scope = u.unit_id.map { h + "|unit:" + $0 } ?? target.id
                s.chat.inputs = [ConversationInput(text: "Keep this exact message\n  and its spacing.", command: [], operationID: "synthetic-sheet-operation", unitID: u.unit_id, launchID: u.launch_id, conversationRevision: u.conversation_revision, draftKey: scope, restoresDraft: false, phase: .unknown, failure: .local("operation_outcome_unknown", "Message acceptance is unknown", hint: "Inspect the original operation before sending again."))]
                s.chat.saveMessageDraft("An independently edited next draft.", target: target, unit: u, store: s)
            }) { s in let (h, u) = unit(s, "planner") ?? (firstHost(s), Unit()); return sheet(UnitTextSheet(host: h, unit: u, rename: false).environment(s)) },
            Screen(name: "rename", kind: .sheet(.narrow), note: "Rename a unit") { s in let (h, u) = unit(s, "planner") ?? (firstHost(s), Unit()); return sheet(UnitTextSheet(host: h, unit: u, rename: true).environment(s)) },
            Screen(name: "adopt", kind: .sheet(.narrow), note: "Adopt a pane as orchestrator") { s in
                let h = firstHost(s); let pane = s.frames[h]?.other?.first ?? OtherPane()
                return sheet(AdoptSheet(host: h, pane: pane).environment(s))
            },
            Screen(name: "remove-host", kind: .sheet(.narrow), note: "Remove a machine") { s in sheet(RemoveHostSheet(host: s.inventory.first { !$0.isLocal } ?? InventoryHost(id: "box-a")).environment(s)) },
            Screen(name: "bring-back", kind: .sheet(.narrow), note: "Confirm a frozen move rollback") { s in
                let move = s.frames.values.flatMap { $0.moves ?? [] }.first { $0.state == "frozen" } ?? MoveRecord()
                return sheet(BringBackSheet(move: move).environment(s))
            },
            Screen(name: "checks", kind: .sheet(.standard), note: "Doctor sheet with a failing and a warning check", prepare: { s in let e = await s.cli.run(["doctor"]); s.doctorChecks = e.data(as: CheckReport.self)?.checks ?? [] }) { s in
                sheet(ChecksSheet(checks: s.doctorChecks).environment(s))
            },
            // In-app tour: every stop, plus the first-setup invitation and a zero-unit path.
            Screen(name: "tour-sidebar", kind: .window, note: "Guided tour step 1; no runtimes or CLI actions", prepare: { s in
                clearUnits(s); GuidedTour.shared.start(s, at: 0)
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "tour-new", kind: .window, note: "Guided tour step 2; no runtimes or CLI actions", prepare: { s in
                clearUnits(s); GuidedTour.shared.start(s, at: 1)
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "tour-palette", kind: .window, note: "Guided tour step 3; no runtimes or CLI actions", prepare: { s in
                clearUnits(s); GuidedTour.shared.start(s, at: 2)
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "tour-terminal", kind: .window, note: "Guided tour step 4; no runtimes or CLI actions", prepare: { s in
                clearUnits(s); GuidedTour.shared.start(s, at: 3)
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "tour-details", kind: .window, note: "Guided tour step 5; no runtimes or CLI actions", prepare: { s in
                clearUnits(s); GuidedTour.shared.start(s, at: 4)
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "tour-appearance", kind: .settings, note: "Guided tour step 6; no runtimes or CLI actions", prepare: { s in
                clearUnits(s); GuidedTour.shared.start(s, at: 5)
            }) { s in AnyView(SettingsView().environment(s)) },
            Screen(name: "tour-invitation", kind: .window, note: "One-time offer after setup", prepare: { s in
                clearUnits(s); GuidedTour.shared.invitation = true
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "tour-live-terminal", kind: .window, note: "Tour highlights an already open mock terminal", prepare: { s in
                openUnit(s, "planner"); GuidedTour.shared.start(s, at: 3)
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "settings-self-test", kind: .settings, note: "General with partial self-test results and a copyable failure remedy", prepare: { $0.settingsTab = "General" }) { s in AnyView(SettingsView().environment(s)) },
            Screen(name: "settings-appearance-sync", kind: .settings, note: "Appearance with optional OS sync enabled", prepare: { s in
                s.settingsTab = "Appearance"; ThemeState.shared.choose("sync")
            }) { s in AnyView(SettingsView().environment(s)) },
            // Settings
            Screen(name: "settings-general", kind: .settings, note: "Settings · General", prepare: { $0.settingsTab = "General" }) { s in AnyView(SettingsView().environment(s)) },
            Screen(name: "settings-appearance", kind: .settings, note: "Settings · Appearance (theme and app icon)", prepare: { $0.settingsTab = "Appearance" }) { s in AnyView(SettingsView().environment(s)) },
            Screen(name: "settings-hosts", kind: .settings, note: "Settings · Hosts", prepare: { $0.settingsTab = "Hosts" }) { s in AnyView(SettingsView().environment(s)) },
            Screen(name: "settings-defaults", kind: .settings, note: "Settings · Defaults", prepare: { $0.settingsTab = "Defaults" }) { s in AnyView(SettingsView().environment(s)) },
            Screen(name: "settings-overrides", kind: .settings, note: "Defaults with host overrides and framework disclosed", prepare: { s in s.settingsTab = "Defaults"; s.settingsModelHost = firstHost(s) }) { s in AnyView(SettingsView().environment(s)) },
            Screen(name: "providers-empty", kind: .settings, note: "Empty providers form") { s in AnyView(ProvidersSettings(fixture: "providers-empty").environment(s)) },
            Screen(name: "providers-configured", kind: .settings, note: "Configured endpoint with host-local key") { s in AnyView(ProvidersSettings(fixture: "providers-configured").environment(s)) },
            Screen(name: "providers-test-failed", kind: .settings, note: "Connection failure and copyable remedy") { s in AnyView(ProvidersSettings(fixture: "providers-test-failed").environment(s)) },
            Screen(name: "providers-models-loaded", kind: .settings, note: "Fetched provider models") { s in AnyView(ProvidersSettings(fixture: "providers-models-loaded").environment(s)) },
            Screen(name: "settings-about", kind: .settings, note: "Settings · About", prepare: { $0.settingsTab = "About" }) { s in AnyView(SettingsView().environment(s)) },
            Screen(name: "theme-live", kind: .window, note: "theme changes on the existing Ghostty surface", settle: 4, prepare: { s in
                ThemeState.shared.choose("airship-dark"); openUnit(s, "planner")
                Task { @MainActor in try? await Task.sleep(for: .seconds(1.5)); ThemeState.shared.choose("cyber-wave") }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "usage-healthy", kind: .sheet(.wide), note: "Healthy plan usage") { s in AnyView(UsagePopover(hosts: s.frames.values.compactMap(\.usage))) },
            Screen(name: "usage-near-limit", kind: .sheet(.wide), note: "Plan usage: near-limit", prepare: { s in
                let envelope = await s.cli.run(["usage-near-limit"], host: nil, timeout: nil)
                if let host = envelope.data(as: UsageData.self)?.hosts?.first { s.frames["studio"]?.usage = host }
            }) { s in AnyView(UsagePopover(hosts: s.frames.values.compactMap(\.usage))) },
            Screen(name: "usage-exhausted", kind: .sheet(.wide), note: "Plan usage: exhausted", prepare: { s in
                let envelope = await s.cli.run(["usage-exhausted"], host: nil, timeout: nil)
                if let host = envelope.data(as: UsageData.self)?.hosts?.first { s.frames["studio"]?.usage = host }
            }) { s in AnyView(UsagePopover(hosts: s.frames.values.compactMap(\.usage))) },
            Screen(name: "usage-unknown", kind: .sheet(.wide), note: "Plan usage: unknown", prepare: { s in
                let envelope = await s.cli.run(["usage-unknown"], host: nil, timeout: nil)
                if let host = envelope.data(as: UsageData.self)?.hosts?.first { s.frames["studio"]?.usage = host }
            }) { s in AnyView(UsagePopover(hosts: s.frames.values.compactMap(\.usage))) },
            Screen(name: "usage-reset-passed", kind: .sheet(.wide), note: "Plan usage: reset-passed", prepare: { s in
                let envelope = await s.cli.run(["usage-reset-passed"], host: nil, timeout: nil)
                if let host = envelope.data(as: UsageData.self)?.hosts?.first { s.frames["studio"]?.usage = host }
            }) { s in AnyView(UsagePopover(hosts: s.frames.values.compactMap(\.usage))) },
            Screen(name: "usage-stale", kind: .sheet(.wide), note: "Plan usage: stale", prepare: { s in
                let envelope = await s.cli.run(["usage-stale"], host: nil, timeout: nil)
                if let host = envelope.data(as: UsageData.self)?.hosts?.first { s.frames["studio"]?.usage = host }
            }) { s in AnyView(UsagePopover(hosts: s.frames.values.compactMap(\.usage))) },
            Screen(name: "controls-states", kind: .page, note: "custom controls: rest, hover, pressed, disabled and keyboard focus") { _ in AnyView(ControlStatesPreview()) },
            Screen(name: "main-collapsed", kind: .window, note: "all hosts collapsed; nondefault permission modes remain visible", prepare: { s in ShellState.shared.collapsedHosts = Set(s.hosts) }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "sidebar-long-labels", kind: .window, note: "long host labels yield to the complete permission mode", prepare: { s in
                let labels = ["Development workstation", "Background workers", "Remote build environment"]
                for index in s.inventory.indices {
                    let label = labels[index % labels.count]
                    s.inventory[index].label = label
                    if let id = s.inventory[index].id { s.frames[id]?.label = label }
                }
            }) { s in AnyView(RootView().environment(s)) },
            Screen(name: "main-hover", kind: .window, note: "forced sidebar hover") { s in AnyView(RootView().environment(s).environment(\.aPreviewState, .hover)) },
            Screen(name: "palette-themes", kind: .window, note: "searchable theme commands", prepare: { s in s.paletteQuery = "Theme:"; s.paletteOpen = true }) { s in AnyView(RootView().environment(s)) },
            // Design system pages
            // The Quit HUD mid-hold, on `raised` (behind-window blur can't be cached into a snapshot).
            Screen(name: "quit-hud", kind: .page, note: "the Hold ⌘Q to Quit HUD, 60 % held") { _ in
                let m = QuitHUDModel(); m.progress = 0.6
                return AnyView(QuitHUD(model: m).frame(width: 248, height: 76).background(P.raised, in: RoundedRectangle(cornerRadius: Radius.r4, style: .continuous)).padding(Space.x24).background(P.canvas))
            },
            Screen(name: "icon-picker", kind: .page, note: "the app icon picker on its own") { _ in AnyView(AppIconPicker().padding(Space.x24).background(P.canvas)) },
            Screen(name: "design-system", kind: .page, note: "every token and component", settle: 1.5) { _ in AnyView(DesignSystemGallery()) },
            Screen(name: "states", kind: .page, note: "error, empty and loading blocks") { _ in
                AnyView(VStack(alignment: .leading, spacing: Space.x16) {
                    ErrorBlock(message: "Preflight failed", hint: "The destination did not answer within 10 s.", command: "airship move check studio:build-auth --to box-a", retry: {})
                    EmptyBlock(title: "Ready for your first agent.", actions: [AEmptyAction("New agent", key: "⌥⌘N") {}, AEmptyAction("Take the tour") {}, AEmptyAction("Add a machine", key: "⌥⇧⌘N") {}], inset: false)
                    LoadingBlock(delay: 0, inset: false)
                }.padding(Space.x24).frame(maxWidth: .infinity, alignment: .leading).background(P.canvas))
            },
        ]
        let themeScreens: [Screen] = AppThemes.all.flatMap { theme -> [Screen] in
            [Screen(name: "theme-\(theme.id)-main", kind: .window, note: "\(theme.name) · inbox", prepare: { _ in ThemeState.shared.choose(theme.id) }) { s in AnyView(RootView().environment(s)) },
             Screen(name: "theme-\(theme.id)-terminal", kind: .window, note: "\(theme.name) · Ghostty palette", settle: 3.5, prepare: { s in ThemeState.shared.choose(theme.id); openUnit(s, "planner") }) { s in AnyView(RootView().environment(s)) }]
        }
        // Grouped sums keep this closure within the type checker's budget.
        let featureScreens: [Screen] = commandScreens + chatWorkScreens + attachmentScreens + findScreens + searchScreens
        return folderScreens + programmaticScreens + signInScreens + blockedScreens + featureScreens + staticScreens + themeScreens
    }()

    static func screen(named name: String) -> Screen? { screens.first { $0.name == name } }

    /// Before the app starts: renders use the system's default (blue) accent whatever this Mac is set to, and
    /// draw as the active app, since a headless launch can never become frontmost.
    static func prepareProcess() {
        let env = ProcessInfo.processInfo.environment
        // Process-local accessibility probe: NSAppearance's accessibility names alias Aqua on some SDKs
        // unless this flag is set. Never write the machine's accessibility preferences.
        if env["AIRSHIP_PREVIEW_CONTRAST"] == "high",
           let method = class_getInstanceMethod(NSWorkspace.self, #selector(getter: NSWorkspace.accessibilityDisplayShouldIncreaseContrast)) {
            let increased: @convention(block) (AnyObject) -> Bool = { _ in true }
            method_setImplementation(method, imp_implementationWithBlock(increased))
        }
        UserDefaults.standard.setVolatileDomain([
            "AppleAccentColor": 4, "AppleHighlightColor": "0.698039 0.843137 1.000000 Blue",
            "theme": env["AIRSHIP_THEME"] ?? (env["AIRSHIP_APPEARANCE"] == "light" ? "airship-light" : "airship-dark"), "lightTheme": "airship-light", "darkTheme": "airship-dark",
            "appearance": env["AIRSHIP_APPEARANCE"] ?? "system",
            "paletteRecents": [], "appIcon": env["AIRSHIP_ICON"] ?? "ink", "explorerHidden": false,
        ], forName: UserDefaults.argumentDomain)
        if let m = class_getInstanceMethod(NSApplication.self, #selector(getter: NSApplication.isActive)) {
            let active: @convention(block) (AnyObject) -> Bool = { _ in true }
            method_setImplementation(m, imp_implementationWithBlock(active))
        }
    }

    /// The screen the environment asks for: `AIRSHIP_PREVIEW_SCREEN`, else the older switches, else `main`.
    static func requestedScreen(env: [String: String]) -> String {
        if let name = env["AIRSHIP_PREVIEW_SCREEN"], !name.isEmpty { return name }
        if env["AIRSHIP_PERMSHEET"] != nil { return "permissions" }
        if env["AIRSHIP_MOVESHEET"] == "1" { return "move-preflight" }
        if env["AIRSHIP_SHORTCUTS"] == "1" { return "shortcuts" }
        if env["AIRSHIP_TERM"] == "1" { return "terminal" }
        if env["AIRSHIP_PALETTE"] != nil { return "palette-query" }
        if env["AIRSHIP_NUMBERS"] == "1" { return "main-numbers" }
        if env["AIRSHIP_EVACUATE_OFFER"] != nil { return "main-evacuate" }
        if env["AIRSHIP_DRAG"] != nil { return "main-drag" }
        return "main"
    }

    /// Window size for a screen: explicit `AIRSHIP_WIDTH`/`AIRSHIP_HEIGHT` win; otherwise the size class, and `nil` means "fit the content".
    static func windowSize(for kind: Kind, size: Size, env: [String: String]) -> CGSize? {
        let w = env["AIRSHIP_WIDTH"].flatMap(Double.init) ?? env["AIRSHIP_SIDEBAR_WIDTH"].flatMap(Double.init)
        let h = env["AIRSHIP_HEIGHT"].flatMap(Double.init) ?? env["AIRSHIP_PREVIEW_HEIGHT"].flatMap(Double.init)
        func pick(_ small: CGSize, _ standard: CGSize, _ large: CGSize) -> CGSize {
            let base: CGSize = size == .small ? small : size == .large ? large : standard
            return CGSize(width: w ?? base.width, height: h ?? base.height)
        }
        switch kind {
        case .window: return pick(CGSize(width: 820, height: 540), CGSize(width: 1180, height: 760), CGSize(width: 1440, height: 1000))
        case .sheet: return size != .standard ? pick(CGSize(width: 820, height: 540), .zero, CGSize(width: 1440, height: 1000)) : (w != nil || h != nil ? CGSize(width: w ?? 480, height: h ?? 600) : nil)
        case .settings: return pick(CGSize(width: 720, height: 480), CGSize(width: 720, height: 560), CGSize(width: 720, height: 800))   // the window's height range (§6.10)
        case .page: return w != nil || h != nil ? CGSize(width: w ?? 820, height: h ?? 1000) : nil   // natural size
        }
    }

    static func showIfRequested(store: AirshipStore) {
        let env = ProcessInfo.processInfo.environment
        guard env["AIRSHIP_PREVIEW"] == "1" else { return }
        if env["AIRSHIP_PREVIEW_LIST"] == "1" {
            for s in screens {
                let kind: String
                switch s.kind { case .window: kind = "window"; case .sheet: kind = "sheet"; case .settings: kind = "settings"; case .page: kind = "page" }
                print("\(s.name)\t\(kind)\t\(s.note)")
            }
            exit(0)
        }
        let name = requestedScreen(env: env)
        guard let screen = screen(named: name) else {
            NSLog("Airship preview: unknown screen %@ (AIRSHIP_PREVIEW_LIST=1 lists them)", name)
            exit(2)
        }
        Task { @MainActor in
            try? await Task.sleep(for: .seconds(0.3))
            guard !store.mock || store.preparePreviewFeed() else {
                NSLog("Airship preview: synthetic feed unavailable"); exit(2)
            }
            let renderedStore: AirshipStore
            if name.hasPrefix("session-reliability-") {
                func contained(_ path: String, root: String) -> Bool {
                    let url = URL(fileURLWithPath: path)
                    let resolved = url.deletingLastPathComponent().resolvingSymlinksInPath()
                        .appendingPathComponent(url.lastPathComponent).resolvingSymlinksInPath()
                    return resolved.path.hasPrefix(URL(fileURLWithPath: root).resolvingSymlinksInPath().path + "/")
                }
                guard env["AIRSHIP_MOCK"] == "1", env["AIRSHIP_TEST_CONTAINED"] == "1", env["AIRSHIP_TEST_NO_SERVICES"] == "1",
                      let fixture = env["AIRSHIP_RELIABILITY_CLI"], let reply = env["AIRSHIP_RELIABILITY_REPLY"], let trace = env["AIRSHIP_RELIABILITY_TRACE_DIR"],
                      let root = env["AIRSHIP_RELIABILITY_ROOT"],
                      contained(fixture, root: root), contained(reply, root: root), contained(trace, root: root),
                      FileManager.default.isExecutableFile(atPath: fixture) else {
                    NSLog("Airship preview: contained synthetic session fixture required"); exit(2)
                }
                let runner = SessionReliabilityRunner(path: fixture, reply: reply, fixtures: store.fixtures)
                guard let preferences = UserDefaults(suiteName: "session-reliability-" + UUID().uuidString) else {
                    NSLog("Airship preview: disposable preferences unavailable"); exit(2)
                }
                renderedStore = AirshipStore(env: [:], runner: runner, preferences: preferences)
                renderedStore.onboarding = nil
                renderedStore.feedUp = true
                renderedStore.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true, units: []), ts: nil))
            } else { renderedStore = store }
            applyLegacy(env: env, store: renderedStore)
            await screen.prepare(renderedStore)
            render(screen, store: renderedStore, env: env)
        }
    }

    private static func applyLegacy(env: [String: String], store: AirshipStore) {
        if let query = env["AIRSHIP_PALETTE"] { store.paletteQuery = query }
        if let reason = env["AIRSHIP_EVACUATE_OFFER"] { store.evacuateOffer = reason }
        if let source = env["AIRSHIP_DRAG"], let colon = source.firstIndex(of: ":") { store.beginDrag(MoveSource(host: String(source[..<colon]), name: String(source[source.index(after: colon)...]))) }
    }

    private static func render(_ screen: Screen, store: AirshipStore, env: [String: String]) {
        let size = env["AIRSHIP_SIZE"].flatMap(Size.init(rawValue:)) ?? .standard
        switch screen.kind { case .sheet, .settings: ownsScopedKeys = true; default: ownsScopedKeys = false }
        let base = ThemeState.shared.nsAppearance
        let dark = base?.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
        let appearance = env["AIRSHIP_PREVIEW_CONTRAST"] == "high"
            ? NSAppearance(named: dark ? .accessibilityHighContrastDarkAqua : .accessibilityHighContrastAqua) : base
        NSApp.appearance = appearance
        var root = screen.make(store)
        // A sheet at `large`, or at an explicit window size, is staged over the main window the way the app
        // presents it, so it clamps to that window's width (§3.12); otherwise it renders at its natural size.
        let explicitSize = env["AIRSHIP_WIDTH"] != nil || env["AIRSHIP_HEIGHT"] != nil
        if case .sheet = screen.kind, size != .standard || explicitSize {
            root = AnyView(ZStack { RootView().environment(store).disabled(true); ASheetStage { root } })
        }
        var isPage = false
        if case .page = screen.kind {
            isPage = true
            // Measure after width is known. NSHostingView's initial fittingSize can overestimate a
            // wrapping page by thousands of points, leaving empty bands in an otherwise valid PNG.
            root = AnyView(root.fixedSize(horizontal: false, vertical: true)
                .onGeometryChange(for: CGSize.self) { $0.size } action: { pageContentSize = $0 })
        }
        // The public contrast value is read-only. Its SDK-exposed writable backing key is used only by
        // this mock harness; shipping controls always read colorSchemeContrast supplied by macOS.
        if env["AIRSHIP_PREVIEW_CONTRAST"] == "high" { root = AnyView(root.environment(\._colorSchemeContrast, .increased)) }
        let host = NSHostingView(rootView: root)
        // An explicit size pins the window; otherwise the hosting view sizes it to the content (sheets, Settings, pages).
        let explicit = windowSize(for: screen.kind, size: size, env: env)
        if explicit != nil { host.sizingOptions = [] }
        // Sheets open at 640 pt so their inner scroll areas lay out, then the hosting view shrinks the window to fit.
        var isSheet = false, isWindow = false
        if case .sheet = screen.kind { isSheet = true }
        if case .window = screen.kind { isWindow = true }
        let frame = explicit ?? CGSize(width: max(200, host.fittingSize.width), height: max(isSheet ? 640 : 120, host.fittingSize.height))
        // The main window is a real titled window with a unified toolbar, as the app shows it (the hosting view
        // bridges the SwiftUI toolbar and title onto it); sheets, Settings and pages have no decorations.
        let style: NSWindow.StyleMask = isWindow ? [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView] : []
        let w = PreviewKeyWindow(contentRect: NSRect(x: 160, y: 100, width: frame.width, height: frame.height), styleMask: style, backing: .buffered, defer: false)
        if isWindow {
            host.sceneBridgingOptions = [.toolbars, .title]
            w.toolbarStyle = .unified
            w.title = "Airship"
        }
        w.contentView = host
        w.appearance = appearance ?? NSApp.effectiveAppearance
        w.backgroundColor = P.nsColor("canvas")
        if isWindow && !AWindowChrome.usesNativeSurfaces { w.titlebarAppearsTransparent = true }
        w.makeKeyAndOrderFront(nil)
        window = w
        // Retire the launch window so one rendered row owns focus and each key is exercised once.
        for other in NSApp.windows where other !== w { other.close() }
        NSApp.activate(ignoringOtherApps: true)
        if let keys = env["AIRSHIP_KEYS"] ?? screen.keys { playKeys(keys) }
        if let out = env["AIRSHIP_SNAPSHOT"] {
            let delay = env["AIRSHIP_SNAPSHOT_DELAY"].flatMap(Double.init) ?? screen.settle
            DispatchQueue.main.asyncAfter(deadline: .now() + delay) {
                host.layoutSubtreeIfNeeded()
                if isPage, explicit == nil, let measured = pageContentSize, measured.height > 0 {
                    w.setContentSize(CGSize(width: frame.width, height: measured.height.rounded(.up)))
                    host.layoutSubtreeIfNeeded()
                }
                // A titled window is captured with its frame view, so the title bar, toolbar and traffic lights show.
                let target: NSView = isWindow ? (w.contentView?.superview ?? host) : host
                if let rep = target.bitmapImageRepForCachingDisplay(in: target.bounds) {
                    target.cacheDisplay(in: target.bounds, to: rep)
                    do { try rep.representation(using: .png, properties: [:])?.write(to: URL(fileURLWithPath: out)); NSLog("Airship snapshot: %@", out) } catch { NSLog("Airship snapshot failed: %@", error.localizedDescription) }
                }
                if env["AIRSHIP_PREVIEW_TRACE"] == "1" {
                    var views: [[String: Any]] = []
                    @MainActor func walk(_ view: NSView) {
                        if view is NSSearchField || view is NSTableView || view is PromptTextView {
                            let r = view.convert(view.bounds, to: host)
                            views.append(["type": String(describing: type(of: view)), "x": r.minX, "y": r.minY, "width": r.width, "height": r.height, "scrollX": (view as? NSTableView)?.enclosingScrollView?.contentView.bounds.minX ?? 0])
                            if screen.name == "sidebar-narrow", let table = view as? NSTableView,
                               let scroll = table.enclosingScrollView {
                                LayoutAssert.check("Source list width", content: table.bounds.width, available: scroll.contentSize.width)
                                LayoutAssert.check("Source list horizontal offset", content: abs(scroll.contentView.bounds.minX), available: 0)
                                LayoutAssert.check("Source list leading edge", content: max(0, -r.minX), available: 0)
                            }
                            if let table = view as? NSTableView, table.numberOfRows > 0 {
                                for index in 0..<min(3, table.numberOfRows) {
                                    if let cell = table.view(atColumn: 0, row: index, makeIfNecessary: false) {
                                        let r = cell.convert(cell.bounds, to: host)
                                        views.append(["type": "cell-\(index)", "x": r.minX, "y": r.minY, "width": r.width, "height": r.height])
                                    }
                                }
                            }
                        }
                        for child in view.subviews { walk(child) }
                    }
                    walk(host)
                    let trace: [String: Any] = ["screen": screen.name, "appearance": w.effectiveAppearance.name.rawValue,
                        "nativeAppearance": w.appearance?.name.rawValue ?? "system", "appAppearance": NSApp.appearance?.name.rawValue ?? "system",
                        "highContrast": env["AIRSHIP_PREVIEW_CONTRAST"] == "high", "accessibilityContrast": NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast, "tourStep": GuidedTour.shared.step ?? -1,
                        "paletteOpen": store.paletteOpen, "settingsTab": store.settingsTab, "terminal": store.terminal?.target ?? "", "views": views,
                        "chatAttachments": store.chat.draftAttachments.map { ["id": $0.id, "path": $0.path, "name": $0.name, "size": String($0.size), "kind": $0.kind, "lines": $0.lines] },
                        "historySearchOpen": store.sheet?.id == "historySearch", "filterText": ShellState.shared.filterText, "findOpen": store.chat.find.open, "findQuery": store.chat.find.query, "findCount": store.chat.find.matches.count, "findSelected": store.chat.find.selected,
                        "chatDraft": store.chat.draft, "chatBrowsing": store.chat.history.browsing,
                        "contextSession": store.chat.contextSession ?? "", "contextAnchor": store.chat.contextAnchor ?? "", "historyEvent": store.historyHit?.event_id ?? "",
                        "inputPhases": store.chat.inputs.map { $0.phase.rawValue }, "inputTexts": store.chat.inputs.map(\.text),
                        "awaitingFirstTranscript": store.chat.awaitingFirstTranscript,
                        "slashSelected": store.chat.composerCommands.selected,
                        "slashDismissed": store.chat.composerCommands.dismissed ?? "",
                        "selectedTool": store.chat.selectedToolID ?? "", "terminalMode": store.terminal.map { store.terminalModes[$0.id] == true } ?? false,
                        "responder": String(describing: type(of: w.firstResponder as Any)),
                        "explorerOpen": store.explorerOpen,
                        "composerFocused": w.firstResponder is PromptTextView, "draft": store.chat.draft,
                        "mockCalls": (store.cli as? MockCLI)?.calls ?? (store.cli as? SessionReliabilityRunner)?.calls ?? [],
                        "shownKey": ShellState.shared.shownKey(store), "pendingText": store.pendingSession?.text ?? "",
                        "launchFailure": store.pendingSession?.failure?.code ?? "", "chatFailure": store.chat.failure?.code ?? "",
                        "replyTexts": store.chat.history.items.compactMap { $0.event.kind == "assistant" ? $0.event.text : nil },
                        "reliabilityStages": reliabilityStages,
                        "transcriptInvocations": (store.cli as? SessionReliabilityRunner)?.transcriptInvocations ?? []]
                    if let data = try? JSONSerialization.data(withJSONObject: trace, options: [.prettyPrinted, .sortedKeys]) {
                        try? data.write(to: URL(fileURLWithPath: out).deletingPathExtension().appendingPathExtension("json"))
                    }
                }
                // Layout assertions (§10): a component wider than its slot fails the render after the snapshot is written.
                if !LayoutAssert.violations.isEmpty {
                    for v in LayoutAssert.violations { NSLog("Airship preview %@: layout violation: %@", screen.name, v) }
                    exit(3)
                }
                if case .settings = screen.kind, abs(host.bounds.width - 720) > 0.5 {
                    NSLog("Airship preview %@: Settings is %.0f pt wide, expected 720", screen.name, host.bounds.width); exit(3)
                }
                NSApp.terminate(nil)
            }
        }
    }

    private final class PreviewKeyWindow: NSWindow {
        override var appearance: NSAppearance? {
            get { super.appearance }
            set {
                guard ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW_CONTRAST"] == "high" else { super.appearance = newValue; return }
                let dark = ThemeState.shared.nsAppearance?.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
                super.appearance = NSAppearance(named: dark ? .accessibilityHighContrastDarkAqua : .accessibilityHighContrastAqua)
            }
        }
        override var canBecomeKey: Bool { true }
        override var canBecomeMain: Bool { true }
        // A headless render cannot activate the app; draw the window as the frontmost one, the way it is used.
        override var isKeyWindow: Bool { true }
        override var isMainWindow: Bool { true }
    }

    private static func playKeys(_ script: String) {
        let codes: [String: UInt16] = ["a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9,
            "b": 11, "q": 12, "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "1": 18, "2": 19, "3": 20, "4": 21, "6": 22,
            "5": 23, "=": 24, "9": 25, "7": 26, "-": 27, "8": 28, "0": 29, "o": 31, "u": 32, "i": 34, "p": 35,
            "[": 33, "]": 30, "return": 36, "l": 37, "j": 38, "k": 40, ";": 41, ",": 43, "/": 44, "n": 45, "m": 46, ".": 47,
            "tab": 48, "space": 49, "delete": 51, "esc": 53, "left": 123, "right": 124, "up": 126, "down": 125]

        for (i, step) in script.split(separator: ",").map(String.init).enumerated() {
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.5 + Double(i) * 0.5) {
                if step.hasPrefix("t:") {
                    for ch in step.dropFirst(2) {
                        if let e = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window?.windowNumber ?? 0, context: nil, characters: String(ch), charactersIgnoringModifiers: String(ch), isARepeat: false, keyCode: 0) { NSApp.postEvent(e, atStart: false) }
                    }
                    return
                }
                let parts = step.split(separator: "+").map(String.init); var mods: NSEvent.ModifierFlags = []
                for m in parts.dropLast() { switch m { case "cmd": mods.insert(.command); case "ctrl": mods.insert(.control); case "shift": mods.insert(.shift); case "opt": mods.insert(.option); default: break } }
                let key = parts.last ?? ""
                let chars = ["return": "\r", "esc": "\u{1b}", "up": "\u{F700}", "down": "\u{F701}", "left": "\u{F702}", "right": "\u{F703}", "space": " ", "tab": "\t", "delete": "\u{7f}"][key] ?? key
                if let e = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: mods, timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window?.windowNumber ?? 0, context: nil, characters: chars, charactersIgnoringModifiers: chars, isARepeat: false, keyCode: codes[key] ?? 0) { NSApp.postEvent(e, atStart: false) }
            }
        }
    }
}

/// Keep synthetic pending-message state outside the production chat and store.
private struct ChatBrowsingPreview: View {
    @Environment(AirshipStore.self) private var store
    var body: some View {
        RootView().onChange(of: store.chat.history.revision) { _, _ in
            store.chat.history.browsing = true; store.chat.history.pending = 3
        }
    }
}

@MainActor private final class SessionReliabilityRunner: CLIRunner {
    nonisolated let path: String?
    let reply: String
    let fallback: MockCLI
    var calls: [[String]] = []
    var failStart = false
    var transcriptInvocations: [[String]] {
        guard let path = ProcessInfo.processInfo.environment["AIRSHIP_RELIABILITY_TRACE_DIR"],
              let files = try? FileManager.default.contentsOfDirectory(at: URL(fileURLWithPath: path), includingPropertiesForKeys: nil) else { return [] }
        return files.compactMap { file in
            guard let data = try? Data(contentsOf: file) else { return nil }
            return try? JSONDecoder().decode([String].self, from: data)
        }
    }

    init(path: String, reply: String, fixtures: URL?) {
        self.path = path; self.reply = reply; fallback = MockCLI(fixtures: fixtures)
    }

    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(CLIArgs.full(args, host: host))
        switch args.first {
        case "config":
            return .success(.object(["config": .object(["defaults": .object(["orchestrator_runtime": .string("claude")])])]))
        case "start":
            try? await Task.sleep(for: .milliseconds(150))
            if failStart {
                return .local("no_capacity", "box-b: no capacity. " + String(repeating: "The existing session and queued work remain available. ", count: 18), hint: "Stop an idle session or select another machine, then retry.")
            }
            return .success(.object(["unit": .object(["host": .string("box-b"), "name": .string("fresh-session"), "role": .string("orchestrator"), "runtime": .string("claude"), "dir": .string("/workspace/project"), "activity": .string("idle")])]))
        case "wait": return .success()
        case "send":
            do {
                try Data("reply".utf8).write(to: URL(fileURLWithPath: reply))
                return .success(.object(["result": .string("sent")]))
            } catch { return .local("fixture_write", "Synthetic reply could not be staged") }
        default: return await fallback.run(args, host: host, timeout: timeout)
        }
    }

    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope {
        .local("fixture_detached", "Synthetic session cannot start detached work")
    }
}

private struct SessionReliabilityPreview: View {
    @Environment(AirshipStore.self) private var store
    let outcome: String
    @State private var started = false

    var body: some View {
        RootView().task {
            guard !started, let runner = store.cli as? SessionReliabilityRunner else { return }
            started = true
            store.beginNew("orchestrator", host: "box-b", folder: "/workspace/project")
            guard let draft = store.pendingSession else { return }
            draft.text = "Keep this exact first message."
            await draft.resolution?.value
            record("draft")
            try? await Task.sleep(for: .milliseconds(250))
            runner.failStart = outcome != "reply"
            let launch = Task { await store.launchDraft(draft) }
            await Task.yield()
            await store.launchDraft(draft)
            await launch.value
            if draft.target == nil {
                record("failure")
                guard outcome == "retry" else { return }
                try? await Task.sleep(for: .milliseconds(250))
                runner.failStart = false
                await store.launchDraft(draft)
            }
            record("launched")
            let launched = store.frames["box-b"]
            store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true, units: []), ts: nil))
            try? await Task.sleep(for: .milliseconds(150))
            record("frame-without-unit")
            if let launched { store.apply(.host(id: "box-b", status: launched, ts: nil)) }
            record("frame-recovered")
            for _ in 0..<60 {
                if store.chat.history.items.contains(where: { $0.event.kind == "assistant" }) { break }
                try? await Task.sleep(for: .milliseconds(50))
            }
            record("reply")
        }
    }

    private func record(_ stage: String) {
        func composerVisible(_ view: NSView) -> Bool {
            if view is PromptTextView && !view.isHiddenOrHasHiddenAncestor { return true }
            return view.subviews.contains(where: composerVisible)
        }
        PreviewWindow.window?.contentView?.layoutSubtreeIfNeeded()
        PreviewWindow.reliabilityStages.append(["stage": stage, "shownKey": ShellState.shared.shownKey(store),
            "pendingText": store.pendingSession?.text ?? "", "chatDraft": store.chat.draft,
            "failure": store.pendingSession?.failure?.code ?? "", "terminal": store.terminal?.target ?? "",
            "startCount": (store.cli as? SessionReliabilityRunner)?.calls.filter { $0.first == "start" }.count ?? 0,
            "sendCount": (store.cli as? SessionReliabilityRunner)?.calls.filter { $0.first == "send" }.count ?? 0,
            "canCompose": store.terminal.map { store.canCompose($0) } ?? false,
            "canSend": store.terminal.map { store.canSend($0) } ?? false,
            "composerVisible": PreviewWindow.window?.contentView.map(composerVisible) ?? false,
            "replyCount": store.chat.history.items.filter { $0.event.kind == "assistant" }.count])
    }
}

/// Native transcript ownership remains intact; this synthetic row is preview-only.
private struct AttachmentPreviewRoot: View {
    @Environment(AirshipStore.self) private var store
    let sent: Bool
    var body: some View {
        RootView().onChange(of: store.chat.history.revision) { _, _ in
            guard sent, !store.chat.history.items.contains(where: { $0.id == "attachment-example" }) else { return }
            store.chat.history.apply([TranscriptEvent(id: "attachment-example", ts: 10000, kind: "user", text: "Review the attached notes and layout.", attachments: [ChatAttachment(name: "notes.md", host_path: "/example/notes.md", size: 2418, kind: "file"), ChatAttachment(name: "layout.png", host_path: "/example/layout.png", size: 148320, kind: "image")])])
            store.chat.draftAttachments = []; store.chat.draft = ""
        }
    }
}
