import Foundation

@main struct TitleCompatibilityHarness {
    static func main() throws {
        var checks = 0
        for metadata in ["", #","title":null,"title_source":null"#, #","title":"Improve search results","title_source":"local","title_edit_supported":true"#, #","title":"Future title","title_source":"future""#] {
            let capabilities = metadata.isEmpty ? "" : #", "title_settings_supported":true"#
            let host = #"{"id":"box-a""# + capabilities + #", "units":[{"id":"box-a:worker","name":"worker","host":"box-a","unit_id":"unit-1","launch_id":"launch-1","conversation_revision":3,"session_id":"session-1""# + metadata + #"}],"history":[{"id":"history-1","name":"worker","session_id":"session-0""# + metadata + "}]}"
            let status = #"{"schema":"airship/v1","ok":true,"command":"status","host":"all","data":{"hosts":["# + host + "]}}"
            let envelope = try JSONDecoder().decode(Envelope.self, from: Data(status.utf8))
            guard let snapshot = envelope.data(as: StatusData.self)?.hosts?.first,
                  let unit = snapshot.units?.first, let history = snapshot.history?.first else { preconditionFailure("Status snapshot lost rows") }
            precondition(unit.displayName == "worker" && unit.commandTarget == "unit-1")
            precondition(unit.session_id == "session-1" && unit.conversation_revision == 3)
            precondition(history.id == "history-1" && history.session_id == "session-0")
            let watch = #"{"schema":"airship/v1","event":{"type":"host","host":"box-a","ts":1,"data":"# + host + "}}"
            guard case .host(let id, let frame, _) = FeedParser.parse(Data(watch.utf8)) else { preconditionFailure("Watch snapshot rejected") }
            precondition(id == "box-a" && frame.units == snapshot.units && frame.history == snapshot.history)
            #if !OLD_APP
            let title = metadata.contains("Improve search") ? "Improve search results" : metadata.contains("Future title") ? "Future title" : nil
            precondition(unit.title == title && unit.visibleTitle == (title ?? "worker"))
            precondition(history.title == title && history.visibleTitle == (title ?? "worker"))
            precondition(unit.title_edit_supported == (metadata.contains("title_edit_supported") ? true : nil))
            #endif
            checks += 1
        }
        print("Title compatibility checks passed: \(checks) status and watch snapshots")
    }
}
