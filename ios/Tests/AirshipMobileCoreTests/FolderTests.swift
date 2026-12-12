import Foundation
@testable import AirshipMobileCore

@MainActor
final class FolderTests {
    func testRequest() throws {
        let connection = try Connection(serverURL: "https://controller.example", token: "demo-only")
        func route(_ path: String, _ prefix: String = "", _ limit: Int = 40, host: String = "box-a") throws -> URLRequest {
            let folder = LaunchFolder(host: host, path: path)
            let read = try CompanionRequest<FolderPage>.folders(folder, prefix: prefix, limit: limit)
            try expectFalse(read.isWrite)
            return try read.encoded(for: connection)
        }
        let request = try route("~/A +&%λ", "ab?")
        try expectEqual(request.httpMethod, "GET")
        try expectNil(request.httpBody)
        try expectEqual(request.url?.absoluteString,
                        "https://controller.example/v1/folders?host=box-a&path=~%2FA%20%2B%26%25%CE%BB&prefix=ab%3F&limit=40")
        let path = "/" + String(repeating: "x", count: 511)
        let prefix = String(repeating: "λ", count: 64)
        _ = try route(path, prefix, 100)
        try expectThrows(try route(path + "x"))
        try expectThrows(try route(path, prefix + "x"))
        for value in ["", "relative", "~someone", "/bad\npath", "/a\0b"] { try expectThrows(try route(value)) }
        for value in ["all", "auto", "other&host=x"] { try expectThrows(try route("~", host: value)) }
        for value in ["a/b", "\n"] { try expectThrows(try route("~", value)) }
        for count in [0, 101] { try expectThrows(try route("~", "", count)) }
    }

    func testReads() async throws {
        let gate = GatedTransport()
        let enabled = LockedBox(true)
        let mismatch = LockedBox(false)
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status":
                let hosts = #"{"hosts":[{"id":"box-a","reachable":true},{"id":"box-b","reachable":true}]}"#
                return reply(request, payload: hosts, groups: enabled.get() ? #"["folders-read"]"# : nil)
            case "folders":
                let host = request.url?.query?.contains("host=box-a") == true ? "box-a" : "box-b"
                if host == "box-a" { _ = try await gate.data(for: request) }
                let data = """
                {"host":"\(mismatch.get() ? "other" : host)","home":"/\(host)","path":"/\(host)","parent":"/",
                 "entries":[{"name":"Project","path":"/\(host)/Project","repository":true,"symlink":false}],"truncated":false}
                """
                return reply(request, payload: data, ok: false, error: #"{"kind":"partial","code":"partial"}"#, host: host)
            default: return statusReply(request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "demo-only")
        store.openThreadDraft(on: "box-a")
        store.editThread(.prompt(" keep this\n"))
        store.searchFolders("P")
        store.editThread(.folder(LaunchFolder(host: "box-a", path: "~/Never local/../A")))
        store.editThread(.worktree(true))
        try expectEqual(store.folders.search, "P")
        try expectEqual(await transport.requests.count, 2)
        await gate.hold("folders")
        store.browseFolder()
        await gate.waitFor("folders")
        try expectEqual(await gate.requests.first?.url?.query, "host=box-a&path=~%2FNever%20local%2F..%2FA&prefix=P&limit=40")
        store.searchFolders("pRo")
        try expectEqual(store.folderAvailability, .loading)
        try await gate.release("folders")
        try await eventually { store.folderAvailability == .available }
        try expectEqual(store.folders.entries.map(\.path), ["/box-a/Project"])
        store.searchFolders("prune")
        try expectTrue(store.folders.entries.isEmpty)

        await gate.hold("folders")
        store.browseFolder()
        await gate.waitFor("folders")
        store.searchFolders("P")
        try expectEqual(store.folderAvailability, .available)
        try await gate.release("folders")
        await gate.hold("folders")
        store.browseFolder()
        await gate.waitFor("folders")
        store.editThread(.host("box-b"))
        try expectEqual(store.folderAvailability, .available)
        try expectFalse(store.threadDraft.worktree)
        try expectEqual(store.folders.search, "")
        store.browseFolder()
        try await eventually { store.folderAvailability == .available }
        try await gate.release("folders")
        await Task.yield()
        try expectEqual(store.folders.entries.map(\.path), ["/box-b/Project"])
        try expectTrue(store.folders.incomplete)
        try expectFalse(try require(store.folders.page).truncated)
        try expectEqual(store.threadDraft.prompt, " keep this\n")
        mismatch.set(true)
        store.browseFolder()
        try await eventually { store.folders.error != nil }
        try expectEqual(store.folders.page?.host, "box-b")
        enabled.set(false)
        await store.refresh()
        try expectNil(store.folders.page)
        try expectEqual(store.folderAvailability, .unsupported)
        store.searchFolders("still searchable")
        await store.refresh()
        try expectEqual(store.folders.search, "still searchable")
        store.browseFolder()
        let requests = await transport.requests
        try expectEqual(requests.filter { $0.url?.lastPathComponent == "folders" }.count, 5)
        try expectTrue(requests.allSatisfy { $0.httpMethod == "GET" && $0.httpBody == nil })
        store.disconnect()
    }

    func testDemo() async throws {
        let connection = try Connection(serverURL: "https://demo.invalid", token: "demo-only")
        let demo = MobileClient(connection: connection, transport: DemoTransport())
        let home = LaunchFolder(host: "workshop", path: "~")
        let result = try await demo.request(.folders(home, prefix: "", limit: 1))
        try expectTrue(result.value.truncated)
        try expectEqual(result.value.entries.count, 1)
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false)
        await store.startDemo()
        store.openThreadDraft(on: "workshop")
        try await eventually { !store.warmingCatalog }
        let planner = try UnitReference(host: "workshop", unit: "planner")
        try expectEqual(store.threadSuggestions.map(\.id), [.live(planner)])
        let choices = store.recentFolders + store.projectFolders
        try expectEqual(choices.map(\.name), ["Garden", "Garden"])
        try expectEqual(choices.map(\.path), ["/demo/Garden", "/demo/Studio/Garden"])
        store.warmLaunchCatalog()
        store.browseFolder("~")
        try expectEqual(store.reads.loading, [.catalog(.options), .folders(host: "workshop", prefix: "")])
        try await eventually { store.folderAvailability == .available }
        try expectEqual(store.folders.page?.parent, "/")
        try expectFalse(store.folders.incomplete)
        store.searchFolders("GAR")
        store.browseFolder()
        try await eventually { store.folderAvailability == .available }
        try expectEqual(store.folders.entries.map(\.path), ["/demo/Garden", "/demo/garden"])
        store.browseFolder("/demo/garden")
        try await eventually { store.folderAvailability == .available }
        try expectEqual(store.folders.page?.path, "/demo/garden")
        store.editThread(.worktree(true))
        store.editThread(.prompt("Unsent"))
        await store.setDemoOffline(true)
        store.openThreadDraft()
        try expectEqual(store.folderAvailability, .stale)
        try expectFalse(store.canBrowse)
        try expectEqual(store.threadSelection?.canStart, false)
        try expectEqual(store.threadSelection?.folder.path, "/demo/garden")
        try expectEqual(store.threadSuggestions.map(\.id), [.live(planner)])
        try expectTrue(store.threadDraft.worktree)
        store.editThread(.folder(choices[1]))
        try expectEqual(store.threadDraft.path, "/demo/Studio/Garden")
        store.openThreadDraft(on: "build-box")
        try expectEqual(store.threadDraft.prompt, "Unsent")
        try expectTrue(store.recentFolders.isEmpty)
        store.disconnect()
        try expectTrue(store.threadDraft.pristine)
        try expectNil(store.folders.page)
    }
}
