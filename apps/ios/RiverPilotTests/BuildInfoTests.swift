import Foundation
import Testing

@testable import RiverPilot

@MainActor
struct BuildInfoTests {
    @Test func labelShowsVersionAndBuild() {
        #expect(BuildInfo(version: "0.1.0", build: "42").label == "0.1.0 (42)")
    }

    @Test func hostAppBundleCarriesVersionAndBuild() {
        let info = BuildInfo(bundle: .main)
        #expect(info.version != "unknown")
        #expect(info.build != "unknown")
    }
}
