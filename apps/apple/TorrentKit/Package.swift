// swift-tools-version: 6.0
// TorrentKit: what the native Mac app is made of.
//
// - TorrentCore: the engine through its C door (crates/apple, built as TorrentCore.xcframework
//   by crates/apple/build.sh into Frameworks/), the engine's types, the app's model, numbers
//   and words, and a stand-in engine for previews and screenshots.
// - TorrentUI: the SwiftUI window (apps/apple/design/canvas is the design it follows).

import PackageDescription

let package = Package(
    name: "TorrentKit",
    platforms: [.macOS(.v15)],
    products: [
        .library(name: "TorrentCore", targets: ["TorrentCore"]),
        .library(name: "TorrentUI", targets: ["TorrentUI"]),
    ],
    targets: [
        // The C door (crates/apple/include/bitspring_torrent.h), as the module TorrentFFI.
        .binaryTarget(name: "TorrentFFI", path: "Frameworks/TorrentCore.xcframework"),
        .target(
            name: "TorrentCore",
            dependencies: ["TorrentFFI"],
            // What the Rust static library needs from the system, as rustc lists it
            // (`cargo rustc -p torrent-apple -- --print native-static-libs`).
            linkerSettings: [
                .linkedFramework("Security"),
                .linkedFramework("CoreFoundation"),
                .linkedFramework("SystemConfiguration"),
                .linkedLibrary("iconv"),
            ]
        ),
        .target(
            name: "TorrentUI",
            dependencies: ["TorrentCore"],
            // Barlow and Barlow Semi Condensed (SIL Open Font License, the licences beside them).
            resources: [.copy("Resources/Fonts")]
        ),
        .testTarget(name: "TorrentCoreTests", dependencies: ["TorrentCore"]),
    ],
    swiftLanguageModes: [.v6]
)
