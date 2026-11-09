import Foundation

enum TmuxHost {
    static let flag = "--tmux-server"
    static var label: String { AppIdentity.tmuxLabel }
    static func runServer() -> Never {
        if AppIdentity.isDevelopment {
            fputs("Airship Dev uses the installed tmux host\n", stderr)
            exit(6)
        }
        if ProcessInfo.processInfo.environment["AIRSHIP_TEST_NO_SERVICES"] == "1" {
            fputs("Airship: service mutations are disabled in tests\n", stderr)
            exit(6)
        }
        let fm = FileManager.default
        guard let executable = ["/opt/homebrew/bin/tmux", "/usr/local/bin/tmux", "/usr/bin/tmux"].first(where: fm.isExecutableFile(atPath:)) else {
            fputs("Airship: tmux not found; install tmux 3.2 or newer\n", stderr); exit(1)
        }
        let environment = ProcessInfo.processInfo.environment
        let configuredSocket = environment["AIRSHIP_TMUX_SOCKET"].flatMap { $0.isEmpty ? nil : $0 }
        if configuredSocket == nil, let customHome = environment["AIRSHIP_HOME"], !customHome.isEmpty {
            let userHome = environment["HOME"] ?? fm.homeDirectoryForCurrentUser.path
            let standard = URL(fileURLWithPath: userHome).appendingPathComponent(".airship").resolvingSymlinksInPath()
            let selected = URL(fileURLWithPath: (customHome as NSString).expandingTildeInPath).resolvingSymlinksInPath()
            if selected != standard {
                fputs("Airship: AIRSHIP_TMUX_SOCKET is required for a custom AIRSHIP_HOME\n", stderr); exit(1)
            }
        }
        let socket = ((configuredSocket ?? "airship") as NSString).expandingTildeInPath
        let socketArgs = [socket.contains("/") ? "-S" : "-L", socket]
        while true {
            let r = Shell.runSync(executable, socketArgs + ["-N", "list-sessions"], timeout: 5)
            if r.err.contains("no server running") || r.err.contains("error connecting") || r.err.contains("No such file") { break }
            if r.timedOut { exit(1) }
            Thread.sleep(forTimeInterval: 15)
        }
        let p = Process(); p.executableURL = URL(fileURLWithPath: executable); p.arguments = socketArgs + ["-f", "/dev/null", "-D"]
        p.standardInput = FileHandle.nullDevice
        do { try p.run() } catch { fputs("Airship: \(error.localizedDescription)\n", stderr); exit(1) }
        p.waitUntilExit(); exit(p.terminationStatus)
    }
}
