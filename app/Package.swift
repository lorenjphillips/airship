// swift-tools-version:6.0
import PackageDescription

let package = Package(
    name: "Airship",
    platforms: [.macOS(.v15)],
    dependencies: [
        .package(url: "https://github.com/Lakr233/libghostty-spm.git", exact: "1.6.20260922"),
    ],
    targets: [
        .executableTarget(
            name: "Airship",
            dependencies: [.product(name: "GhosttyTerminal", package: "libghostty-spm")],
            path: "Sources/Airship",
            resources: [.copy("AppIcons"), .copy("ProviderLogos")],   // symlink to ../../Resources/AppIcons (system.md §4.4); build.sh copies the real files into the bundle
            swiftSettings: [.swiftLanguageMode(.v5)]
        ),
        .testTarget(name: "AirshipTests", dependencies: ["Airship"],
                    swiftSettings: [.swiftLanguageMode(.v5)])
    ]
)
