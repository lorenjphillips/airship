import Foundation
import CryptoKit

extension NativeChecks {
    func distribution() throws {
        guard let staged = ProcessInfo.processInfo.environment["AIRSHIP_STAGED_APP"] else {
            throw CheckFailure(description: "PENDING: set AIRSHIP_STAGED_APP to a staged native bundle")
        }
        let bundle = URL(fileURLWithPath: staged)
        guard let info = try PropertyListSerialization.propertyList(from: Data(contentsOf: bundle.appendingPathComponent("Contents/Info.plist")), format: nil) as? [String: Any],
              let executableName = info["CFBundleExecutable"] as? String,
              let version = info["CFBundleShortVersionString"] as? String,
              let cliVersion = info["AirshipCLIVersion"] as? String else { throw CheckFailure(description: "Invalid bundle metadata") }
        let executable = bundle.appendingPathComponent("Contents/MacOS/" + executableName)
        let cli = bundle.appendingPathComponent("Contents/Resources/cli")
        try equal(info["CFBundleIdentifier"] as? String, ProcessInfo.processInfo.environment["AIRSHIP_BUNDLE_ID"] ?? "party.airship.app", "Bundle identifier")
        try equal(info["CFBundlePackageType"] as? String, "APPL", "Package type")
        try equal(info["LSMinimumSystemVersion"] as? String, "15.0", "Deployment minimum")
        try equal(info["LSApplicationCategoryType"] as? String, "public.app-category.developer-tools", "Application category")
        try equal(info["CFBundleSupportedPlatforms"] as? [String], ["MacOSX"], "Platforms")
        try equal(info["CFBundleInfoDictionaryVersion"] as? String, "6.0", "Info version")
        try require(!(info["NSHumanReadableCopyright"] as? String ?? "").isEmpty, "Legal notice missing")
        try require(info["NSHighResolutionCapable"] as? Bool == true, "High resolution capability")
        try require((info["CFBundleVersion"] as? String ?? "").range(of: #"^[0-9]+(\.[0-9]+)*$"#, options: .regularExpression) != nil, "Build number")
        try require(version.range(of: #"^[0-9][A-Za-z0-9.+-]*$"#, options: .regularExpression) != nil, "Version syntax")
        try equal(version, cliVersion, "Matching app and CLI versions")
        let sdk = info["DTSDKName"] as? String ?? ""
        let major = Int(sdk.replacingOccurrences(of: "macosx", with: "").split(separator: ".").first ?? "") ?? 0
        try require(major >= 26, "Packaging SDK must be macOS 26 or later")
        let load = try run(["otool", "-l", executable.path])
        let linked = try matches(#"(?m)^\s+sdk ([0-9]+)(?:\.[0-9]+)*$"#, in: load.out)
        try require(!linked.isEmpty && linked.allSatisfy { (Int($0) ?? 0) >= 26 }, "Linked SDK must include modern chrome")
        for file in ["airship", "SHA256SUMS", "install.sh", "LICENSES.txt"] { try require(FileManager.default.fileExists(atPath: cli.appendingPathComponent(file).path), "Missing native CLI file " + file) }
        let bytes = try Data(contentsOf: cli.appendingPathComponent("airship"))
        let checksum = SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
        let checksums = try String(contentsOf: cli.appendingPathComponent("SHA256SUMS"), encoding: .utf8)
        let rows = checksums.split(separator: "\n").map { $0.split(whereSeparator: \.isWhitespace).map(String.init) }
        try require(rows.contains { $0.count == 2 && $0[0].lowercased() == checksum && ["airship", "*airship", "./airship"].contains($0[1]) }, "Native CLI checksum mismatch")
        try require(FileManager.default.isExecutableFile(atPath: cli.appendingPathComponent("airship").path), "Native CLI not executable")
        let versionResult = try run([cli.appendingPathComponent("airship").path, "version", "--json"])
        let envelope = try JSONSerialization.jsonObject(with: Data(versionResult.out.utf8)) as? [String: Any] ?? [:]
        try equal((envelope["data"] as? [String: Any])?["version"] as? String, cliVersion, "Native executable version")
        if let enumerator = FileManager.default.enumerator(at: bundle, includingPropertiesForKeys: [.isRegularFileKey]) {
            for case let url as URL in enumerator where url != executable && url != cli.appendingPathComponent("airship") {
                if try url.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile == true {
                    try require(!FileManager.default.isExecutableFile(atPath: url.path) && !["dylib", "so"].contains(url.pathExtension), "Unexpected executable code: " + url.lastPathComponent)
                }
            }
        }
        let resourceRoot = bundle.appendingPathComponent("Contents/Resources")
        let iconDirectories = FileManager.default.enumerator(at: resourceRoot, includingPropertiesForKeys: nil)?
            .compactMap { $0 as? URL }.filter { $0.lastPathComponent == "AppIcons" }
        try equal(iconDirectories?.map(\.standardizedFileURL), [resourceRoot.appendingPathComponent("AppIcons", isDirectory: true).standardizedFileURL], "Single staged icon directory")
        let relocated = work.appendingPathComponent("Relocated.app")
        try FileManager.default.copyItem(at: bundle, to: relocated)
        let profile = "(version 1)(allow default)(deny file-read* (subpath " + String(data: try JSONSerialization.data(withJSONObject: app.appendingPathComponent(".build").path, options: .fragmentsAllowed), encoding: .utf8)! + "))"
        let relocatedExecutable = relocated.appendingPathComponent("Contents/MacOS/" + executableName).path
        let command = ProcessInfo.processInfo.environment["AIRSHIP_BUILD_READS_DENIED"] == "1" ? [relocatedExecutable] : ["sandbox-exec", "-p", profile, relocatedExecutable]
        let resources = try run(command, environment: ["AIRSHIP_MOCK":"1", "AIRSHIP_PREVIEW":"1", "AIRSHIP_CHECK_RESOURCES":"1"], timeout: 30)
        try equal(Set(resources.out.split(separator: "\n").map(String.init)), ["icons: ok", "terminal: ok", "terminfo: ok"], "Relocated resources")
        let image = work.appendingPathComponent("distribution.png")
        try run(command, environment: ["AIRSHIP_MOCK":"1", "AIRSHIP_PREVIEW":"1", "AIRSHIP_SNAPSHOT":image.path, "AIRSHIP_APPEARANCE":"dark"], timeout: 30)
        try require(FileManager.default.fileExists(atPath: image.path), "Relocated preview missing")
        try run([app.appendingPathComponent("dist/sign.sh").path, "--unsigned", relocated.path], timeout: 300)
        try run(["codesign", "--verify", "--deep", "--strict", "--verbose=2", relocated.path])
        let details = try run(["codesign", "-dv", "--verbose=2", relocated.path])
        try require(details.err.split(separator: "\n").contains { $0.hasPrefix("CodeDirectory") && $0.contains("runtime") }, "Missing hardened runtime")
        try run([app.appendingPathComponent("dist/verify.sh").path, "--unsigned", relocated.path], timeout: 300)
        print("Native staged bundle, checksums, resources, relocation and signing checks passed")
    }
}
