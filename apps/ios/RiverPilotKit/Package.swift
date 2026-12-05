// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "RiverPilotKit",
    platforms: [.iOS(.v17), .macOS(.v14)],
    products: [
        .library(name: "RiverPilotKit", targets: ["RiverPilotKit"]),
        .executable(name: "river-pilot-fake-host", targets: ["river-pilot-fake-host"]),
    ],
    dependencies: [
        .package(url: "https://github.com/swiftlang/swift-markdown.git", exact: "0.8.0"),
        .package(path: "../RiverPilotSync"),
    ],
    targets: [
        .target(
            name: "RiverPilotKit",
            dependencies: [
                .product(name: "Markdown", package: "swift-markdown"),
                .product(name: "RiverPilotSync", package: "RiverPilotSync"),
            ],
            swiftSettings: [.enableUpcomingFeature("StrictConcurrency")]
        ),
        .target(name: "RiverPilotFixtureHost", dependencies: ["RiverPilotKit"]),
        .executableTarget(
            name: "river-pilot-fake-host",
            dependencies: ["RiverPilotKit", "RiverPilotFixtureHost"]
        ),
        .testTarget(
            name: "RiverPilotKitTests",
            dependencies: [
                "RiverPilotKit", "RiverPilotFixtureHost",
                .product(name: "RiverPilotSync", package: "RiverPilotSync"),
            ],
            resources: [.copy("Resources")]
        ),
    ]
)
