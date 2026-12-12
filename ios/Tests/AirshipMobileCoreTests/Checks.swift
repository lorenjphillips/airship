import Foundation

struct CheckFailure: Error, CustomStringConvertible {
    let description: String
    init(_ message: String, file: StaticString = #fileID, line: UInt = #line) {
        description = "\(file):\(line): \(message)"
    }
}

func expectEqual<T: Equatable>(_ actual: T, _ expected: T,
                               file: StaticString = #fileID, line: UInt = #line) throws {
    guard actual == expected else { throw CheckFailure("Expected \(expected), received \(actual)", file: file, line: line) }
}
func expectTrue(_ value: Bool, file: StaticString = #fileID, line: UInt = #line) throws {
    guard value else { throw CheckFailure("Expected true", file: file, line: line) }
}
func expectFalse(_ value: Bool, file: StaticString = #fileID, line: UInt = #line) throws {
    guard !value else { throw CheckFailure("Expected false", file: file, line: line) }
}
func expectNil<T>(_ value: T?, file: StaticString = #fileID, line: UInt = #line) throws {
    guard value == nil else { throw CheckFailure("Expected nil", file: file, line: line) }
}
func expectThrows<T>(_ expression: @autoclosure () throws -> T, _ message: String = "", file: StaticString = #fileID, line: UInt = #line) throws {
    do { _ = try expression() } catch { return }
    throw CheckFailure("Expected an error. \(message)", file: file, line: line)
}
func require<T>(_ value: T?, file: StaticString = #fileID, line: UInt = #line) throws -> T {
    guard let value else { throw CheckFailure("Required a value", file: file, line: line) }
    return value
}
func fail(_ message: String, file: StaticString = #fileID, line: UInt = #line) throws -> Never {
    throw CheckFailure(message, file: file, line: line)
}

@main
struct MobileChecks {
    @MainActor
    static func main() async throws {
        var failures: [String] = []
        var passed = 0
        func run(_ name: String, _ test: () async throws -> Void) async {
            do { try await test(); passed += 1; print("PASS \(name)") }
            catch { failures.append(name); print("FAIL \(name): \(error)") }
        }
        let client = ClientTests()
        await run("connection validation", client.testConnectionRejectsInsecureAndAmbiguousAddresses)
        await run("routes and verbatim bodies", client.testOnlyAgreedRoutesAndVerbatimBodies)
        await run("tolerant wire models", client.testTolerantModelsAndQualifiedTargets)
        await run("partial status", client.testPartialStatusRemainsUsable)
        await run("server refusal and redaction", client.testServerRefusalRetainsMessageHintAndCodeWithoutSecret)
        await run("redirect refusal", client.testEveryRedirectIsRefusedAndWritesAreNeverRetried)
        await run("uncertain writes without retry", client.testUnknownWriteOutcomeDoesNotRetry)
        await run("response validation", client.testReadRejectsWrongSchemaOriginAndOversizedResponse)
        await run("name-only peek identity", client.testPeekAcceptsNameAndInternalIDForNameOnlyStatusRow)
        await run("input validation before request", client.testValidationDoesNotIssueARequest)
        await run("bridge UTF-8 text boundary", client.testBridgeTextLimitAcceptsExactUTF8Boundary)
        await run("answer receipt identity and delivery", client.testAnswerRequiresMatchingAnsweredDecisionAndKnownDelivery)
        await run("ephemeral session and redirect delegate", client.testSessionDisablesPersistenceAndDelegateNeverFollowsRedirects)
        await run("interactive demo and offline", client.testDemoExercisesReadsWritesAndOfflineWithoutServices)
        await run("native send scoped unit receipt", client.testNativeSendReceiptAcceptsScopedUnitName)
        await run("native operation inspection without replay", client.testNativeOperationUncertaintyRetainsInspectionWithoutRetry)
        await run("native partial host cache precedence", client.testNativeFailedHostMergesReturnedFieldsBeforeCache)
        await run("conversation send and legacy body across rename", ConversationTests().testSendContract)
        await run("stale launch, revision and read-only sessions", ConversationTests().testStaleAndReadOnly)
        await run("legacy session replacement", ConversationTests().testLegacyReplacement)
        await run("takeover reset and explicit recovery", ConversationTests().testTakeoverAndRecovery)
        await run("selection and revision switch during send", ConversationTests().testSlowSend)
        await run("bound send limits and background uncertainty", ConversationTests().testBackgroundAndLimits)
        await run("live settings provider, pending and busy", LiveSettingsTests().testSettings)
        await run("account restart consent and uncertainty", LiveSettingsTests().testRestart)
        await run("cancel, refusal and stale settings", LiveSettingsTests().testInvalidation)
        await run("history demo, conflict and one navigation", HistoryTests().testDemo)
        await run("bounded history and stale reviews", HistoryTests().testStale)
        await run("expired resume review feedback", HistoryTests().testExpiredReview)
        await run("resume retry after session exits before status", HistoryTests().testExitedResume)
        await run("changed history host and dismissed review", HistoryTests().testLateReplies)
        await run("resume conflict and lost receipts", HistoryTests().testReceipts)
        await run("reviewed stop, restart and archive in demo", SessionActionTests().testLifecycle)
        await run("bound title edit and automatic reset", SessionActionTests().testTitle)
        await run("server title receipts across turns", SessionActionTests().testTitleReceipts)
        await run("lifecycle reviews follow process phase", SessionActionTests().testPhase)
        await run("stale reviews, lane refusal and matching undo", SessionActionTests().testRestrictions)
        await run("session refusal and uncertain receipts", SessionActionTests().testFailure)
        await run("stale demo, moves and command results", InspectionTests().testDemo)
        await run("scoped host refresh, partial errors and diagnostics", InspectionTests().testHost)
        await run("bound lane results and limited output", InspectionTests().testLane)
        await run("context permissions, cooldown and stale reviews", ContextControlTests().testGuards)
        await run("exact refresh and nudge requests", ContextControlTests().testRequests)
        await run("context refusals and uncertain delivery", ContextControlTests().testOutcomes)
        await run("late context receipt on a replacement launch", ContextControlTests().testLate)
        await run("demo nudges and pending handoff", ContextControlTests().testDemo)
        let usage = UsageTests()
        await run("usage window clock and exhaustion", usage.testClock)
        await run("host reports, partial refresh and opt-in", usage.testReports)
        await run("bounded reports and late replies", usage.testReportLifetime)
        await run("usage demo and credential-free snapshots", usage.testDemo)
        await run("queue guards and legacy status", QueueTests().testRestrictions)
        await run("queue conflicts, exact text and busy writes", QueueTests().testConflictAndBusy)
        await run("queue refresh during an older poll", QueueTests().testOlderPoll)
        await run("queue order and uncertain receipts", QueueTests().testOrderAndReceipts)
        await run("demo queue edits, moves and confirmations", QueueTests().testDemoQueue)
        await run("Unicode insertion, path and paste ownership", ComposerTests().testInsertion)
        await run("bounded command index, skills and stale suggestions", ComposerTests().testCommands)
        await run("composer capability and selection gates", ComposerTests().testGates)
        await run("command and dialog reads during catalog refresh", ComposerTests().testConcurrentReads)
        await run("interrupt confirmation through hook updates, idle and uncertain results", ComposerTests().testInterrupt)
        let companion = CompanionTests()
        await run("optional capabilities and replacement", companion.testCapabilities)
        await run("partial diagnostics and redaction", companion.testPartialRedaction)
        await run("reject invalid data and block write replays", companion.testValidationAndReplay)
        await run("independent and coalesced host reads", companion.testIndependentReads)
        await run("bounded reads and cancellation", companion.testReadBounds)
        await run("last good output and eviction", companion.testOutputRetention)
        let search = SearchTests()
        await run("literal find stepping and legacy output", search.testFind)
        await run("keep the newest 300 hits", search.testLimit)
        await run("exact search paging, partial hosts and expiration", search.testPages)
        await run("switch query during delayed search and missing anchor", search.testCancellation)
        await run("read-only archived context and live return", search.testContext)
        let timeline = TimelineTests()
        await run("transcript edits, tools and resets", timeline.testMerge)
        await run("timeline and cache bounds", timeline.testBounds)
        await run("full message, earlier anchor and Jump to latest", timeline.testPaging)
        await run("expired cursors and indexed recovery", timeline.testRecovery)
        await run("unavailable history, binding checks and legacy peek", timeline.testUnavailable)
        await run("selected conversation read fences", timeline.testFences)
        let detail = DetailTests()
        await run("demo chat paging, follow, draft and fallback", detail.testDemo)
        await run("full message retry and exact copy", detail.testFull)
        await run("legacy detail, tab handoff and expansion pruning", detail.testOwnership)
        let chat = ChatTests()
        await run("turn kinds and exact copy", chat.testTurns)
        await run("Markdown, lists, quotes and tables", chat.testMarkdown)
        await run("inline formatting across soft breaks", chat.testSoftBreaks)
        await run("inert resources and malformed Markdown", chat.testLinksAndMalformedInput)
        await run("streaming fences and stable blocks", chat.testStreamingCode)
        await run("nested fences and indented code", chat.testIndentedCode)
        await run("list depth after a fence", chat.testListContinuation)
        await run("diff context and following list", chat.testDiffBoundary)
        await run("unified diffs", chat.testDiff)
        await run("tool phases and unknown tools", chat.testTool)
        await run("bounded chat preparation", chat.testBounds)
        let phone = PhoneSettingsTests()
        await run("phone preferences and demo isolation", phone.testPreferences)
        await run("stale credentials, replacement and failed forget", phone.testRecovery)
        await run("empty, legacy, restricted and reconnecting bridges", phone.testBridgeAccess)
        await run("redacted phone diagnostics across foreground changes", phone.testDiagnostics)
        let keychain = KeychainTests()
        await run("device-only Keychain attributes", keychain.testDeviceOnlyStorageRoundTripAndExplicitRemoval)
        await run("Keychain failure without fallback", keychain.testLockedKeychainNeverFallsBackOrDeletesOldCredentials)
        let sessions = SessionDirectoryTests()
        await run("host-local tree and detached lanes", sessions.testHierarchy)
        await run("ambiguous sessions stay read-only", sessions.testInvalidRowsAreReadOnly)
        await run("demo tree search and disclosure", sessions.testDisclosureAndSearch)
        await run("stable routing across rename and replacement", sessions.testStableRouting)
        await run("stable targets require matching receipts", sessions.testStableReceiptValidation)
        await run("failed host retains session tree", sessions.testFailedHostKeepsTree)
        let lanes = LaneTests()
        await run("configured lane review, one launch and grouped navigation", lanes.testLaunch)
        await run("lane references, choices, capacity and stale catalogs", lanes.testValidation)
        await run("late lane receipt after reconnect", lanes.testLateCompletion)
        await run("lane refusal and uncertain launches across reconnect", lanes.testUncertainty)
        let folders = FolderTests()
        await run("folder encoding and bounds", folders.testRequest)
        await run("partial folders, late host replies and read-only edits", folders.testReads)
        await run("demo picker and offline draft restoration", folders.testDemo)
        await run("reviewed start, exact first prompt and idle", StartTests().testDemo)
        await run("stale start selection and capacity", StartTests().testInvalidation)
        await run("uncertain start, status and request identity", StartTests().testUncertain)
        await run("disconnect during start", StartTests().testDisconnect)
        let launch = LaunchTests()
        await run("launch model and provider identity", launch.testModelIdentity)
        await run("launch role defaults and ordered fallback", launch.testTierFilters)
        await run("launch tier runtime, provider and account availability", launch.testTierAvailability)
        await run("launch catalog degradation", launch.testPickerAvailability)
        await run("launch metadata permissions", launch.testPickerPermissions)
        await run("framework routes and demo review", launch.testPickerDemo)
        await run("host-scoped folders and sessions", launch.testSuggestions)
        await run("cold defaults and edited drafts", launch.testLateRefresh)
        await run("edits between status and catalog reads", launch.testEditsBeforeCatalog)
        await run("catalog priority during polls and replacement reads", launch.testReadPriority)
        await run("partial catalogs, capacity and exhaustion", launch.testPartialCatalog)
        await run("recent output during catalog reads", launch.testOutputDuringWarm)
        await run("foreground catalog reads and retention", launch.testWarming)
        let inbox = InboxTests()
        await run("host-scoped asks, proposal retention and exact options", inbox.testHostScopedCards)
        await run("proposals and uncertain delivery never post", inbox.testReadOnlyActionsAndDelivery)
        await run("runtime blockers independent of activity", inbox.testBlockers)
        await run("dialog review, confirmation and one dispatch", DialogTests().testChoice)
        await run("changed, destructive and closed choices", DialogTests().testChanges)
        await run("dialog handoff and malformed evidence", DialogTests().testHandoff)
        await run("dialog read refusal, timeout and retry", DialogTests().testReadFailures)
        await run("uncertain dialog delivery and receipt identity", DialogTests().testUncertain)
        await run("dialog selection, reconnect and late response", DialogTests().testLifetime)
        await run("interactive permission demo", DialogTests().testDemo)
        let alerts = AlertTests()
        await run("foreground transitions, privacy and launch identity", alerts.testTransitions)
        await run("outage threshold, gap and recovery", alerts.testOutages)
        await run("host-qualified alert navigation and drafts", alerts.testRoutes)
        await run("delayed decision and runtime blocker routes", alerts.testEventRoutes)
        await run("bounded alerts, resume and disconnect", alerts.testLifetime)
        await run("searchable destinations", alerts.testSwitcher)
        let store = StoreTests()
        await run("demo isolation and offline snapshot", store.testDemoDoesNotReadOrWriteCredentialsAndRetainsOfflineSnapshot)
        await run("connection and credential failures", store.testConnectFailureAndCredentialFailureDoNotEstablishConnection)
        await run("connection generation replacement", store.testOldConnectCannotReplaceNewConnectionOrSaveOldToken)
        await run("late status and output after disconnect", store.testDisconnectRejectsLateStatusAndOutput)
        await run("foreground write cancellation without replay", store.testForegroundTransitionCancelsWriteAndNeverReplaysIt)
        await run("cancelled reads release loading state", store.testCancelledReadTasksReleaseLoadingFlags)
        await run("inbox failure disables answers", store.testInboxFailureKeepsDecisionsVisibleButDisablesAnswers)
        await run("verbatim recommendation and queue receipt", store.testAnswerUsesExactRecommendationAndReportsQueuedDelivery)
        await run("failed credential removal and retry", store.testFailedForgetClosesConnectionAndOffersExplicitRetry)
        await run("older inbox read after answer", store.testOlderInboxReadCannotResurrectAcknowledgedAnswer)
        await run("duplicate send suppression", store.testDuplicateSendWhilePendingIsNotSubmitted)
        await run("cancelled connect cleanup", store.testCancelledConnectDoesNotPersistCredentialsOrStayConnecting)
        await run("detail selection polling ownership", store.testOldDetailCannotClearNewDetailPollingForSameSession)
        await run("connection-scoped drafts across selections", store.testDraftsSurviveSelectionChangesAndAreScopedToConnectionAndWriteKey)
        await run("slow send exact UTF-8 draft clearing", store.testSlowSendClearsOnlyExactSubmittedUTF8Draft)
        await run("slow answer draft preservation", store.testSlowAnswerPreservesNewerDraftAndClearsOnlySubmittedDraft)
        await run("failed and uncertain draft recovery", store.testFailedAndUncertainWritesKeepDraftsAndRequireExplicitRecovery)
        await run("late write after connection replacement", store.testLateWriteCannotClearReplacementConnectionDraft)
        await run("partial inbox retention and recovery", store.testPartialInboxRetainsFailedHostAndOnlyPausesItsAnswers)
        await run("unreachable host cached state and write gating", store.testUnreachableHostKeepsCachedSessionsAndDisablesWrites)
        await run("current uncertain answer retains draft and card", store.testCurrentUnknownAnswerRetainsDraftAndCardWithoutReplay)
        await run("queued answer later becomes unknown", store.testQueuedAnswerCanReturnAsUnknownWithoutEnablingAnswer)
        print("\(passed) checks passed; \(failures.count) failed")
        if !failures.isEmpty { throw CheckFailure("Failed: " + failures.joined(separator: ", ")) }
    }
}
