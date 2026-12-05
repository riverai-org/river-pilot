// swift-tools-version: 6.0
import PackageDescription

// `scripts/build-sync.sh` writes `Artifacts/` and `Sources/RiverPilotSync/` from the
// `river-pilot-mobile-ffi` crate; the package does not resolve before it has run.
let package = Package(
    name: "RiverPilotSync",
    platforms: [.iOS(.v17), .macOS(.v14)],
    products: [
        .library(name: "RiverPilotSync", targets: ["RiverPilotSync"])
    ],
    targets: [
        .binaryTarget(name: "RiverPilotMobileFFI", path: "Artifacts/RiverPilotMobileFFI.xcframework"),
        .target(
            name: "RiverPilotSync",
            dependencies: ["RiverPilotMobileFFI"],
            // The frameworks and libraries the static library links, as
            // `cargo rustc -- --print native-static-libs` lists them for
            // each target (iroh's network watching and DNS among them),
            // less libSystem and libobjc, which every Swift link has.
            linkerSettings: [
                .linkedFramework("Foundation"),
                .linkedFramework("CoreFoundation"),
                .linkedFramework("Security"),
                .linkedFramework("SystemConfiguration"),
                .linkedFramework("Network", .when(platforms: [.iOS])),
                .linkedLibrary("resolv", .when(platforms: [.iOS])),
                .linkedLibrary("iconv"),
            ]
        ),
        .testTarget(name: "RiverPilotSyncTests", dependencies: ["RiverPilotSync"]),
    ]
)
