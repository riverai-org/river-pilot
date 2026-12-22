import Foundation
import RiverPilotKit
import Testing

@testable import RiverPilot

/// Docs as one list of every computer's documents, and the marks the phone keeps on briefs.
@MainActor
struct BriefAndPlanListTests {
    private func brief(_ id: String, at: String, revision: Double = 1, host: String? = nil) -> BriefSummary {
        BriefSummary(id: id, title: id, at: at, revision: revision, host: host)
    }

    @Test func everyComputersBriefsAreOneListNewestFirst() {
        let merged = Listed<BriefSummary>.merged([
            (host: "mac", docs: [brief("a", at: "2026-12-01T10:00:00Z"), brief("c", at: "2026-12-03T10:00:00Z")]),
            (host: "studio", docs: [brief("b", at: "2026-12-02T10:00:00Z")]),
        ])
        #expect(merged.map(\.documentId) == ["c", "b", "a"])
        #expect(merged.map(\.host) == ["mac", "studio", "mac"])
        #expect(merged.map(\.ref) == [DocRef(host: "mac", id: "c"), DocRef(host: "studio", id: "b"), DocRef(host: "mac", id: "a")])
    }

    /// Two paired computers each list the other's: a brief shows once, and its owner is the one asked.
    @Test func aBriefTwoComputersListShowsOnceUnderItsOwner() {
        let merged = Listed<BriefSummary>.merged([
            (host: "mac", docs: [brief("shared", at: "2026-12-01T10:00:00Z", host: "studio"), brief("mine", at: "2026-12-01T09:00:00Z")]),
            (host: "studio", docs: [brief("shared", at: "2026-12-01T10:00:00Z", host: "studio")]),
        ])
        #expect(merged.map(\.documentId) == ["shared", "mine"])
        #expect(merged.first?.host == "studio")
        #expect(merged.first?.owner == "studio")
        // The owner being away, the computer that still lists it is asked.
        let away = Listed<BriefSummary>.merged([(host: "mac", docs: [brief("shared", at: "2026-12-01T10:00:00Z", host: "studio")])])
        #expect(away.first?.host == "mac")
        #expect(away.first?.owner == "studio", "its marks stay its owner's")
    }

    @Test func marksAreKeptInTheSettingsTheyWereGiven() throws {
        let suite = "brief-marks-app-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let listed = Listed<BriefSummary>.merged([(host: "mac", docs: [brief("a", at: "2026-12-01T10:00:00Z", revision: 2)])])[0]
        let marks = BriefMarks(defaults: defaults)
        #expect(marks.isUnread(listed))
        marks.setRead(true, listed)
        marks.setArchived(true, listed)
        let relaunched = BriefMarks(defaults: defaults)
        #expect(!relaunched.isUnread(listed))
        #expect(relaunched.isArchived(listed))
        #expect(relaunched.shows(.archived, listed) && !relaunched.shows(.all, listed))
        #expect(BriefMarks(defaults: .standard).state.read[BriefMarkState.key(host: "mac", id: "a")] == nil, "another model's marks are its own")
        relaunched.prune(owner: "mac", keeping: [])
        #expect(BriefMarks(defaults: defaults).state == BriefMarkState())
    }

    @Test func aBriefReadsBareOrWrappedAndSaysWhetherItIsRich() throws {
        let bare: JSONValue = ["id": "b", "title": "T", "text": "Words", "html": "<html><body>Page</body></html>", "revision": 3]
        let brief = try BriefDetail.decode(bare)
        #expect(brief.richHTML != nil && brief.markdown == "Words" && brief.revision == 3)
        #expect(try BriefDetail.decode(["brief": bare]) == brief)
        let plain = try BriefDetail.decode(["id": "b", "text": "Words", "html": .null])
        #expect(plain.richHTML == nil)
        #expect(try BriefDetail.decode(["id": "b", "html": "  "]).richHTML == nil)
    }

    @Test func hiddenTabBriefDoesNotMarkUnreadBriefReadUntilVisible() async throws {
        let suite = "brief-hidden-tab-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(), pairings: InMemoryDirectPairingStore(),
            transportKeys: InMemoryTransportKeyStore(), removals: InMemoryPendingRemovalStore(),
            defaults: defaults)
        let summary = brief("b1", at: "2026-12-19T12:00:00Z", revision: 1)
        let listed = Listed(host: "mac", owner: "mac", doc: summary, documentId: "b1", at: summary.at)
        #expect(model.briefMarks.isUnread(listed))

        await BriefDetailView.openIfVisible(
            isVisible: { false },
            preloaded: nil,
            current: { DocRef(host: "mac", id: "b1") },
            index: model.documents,
            marks: model.briefMarks,
            store: model.store,
            setError: { _ in })
        #expect(model.briefMarks.isUnread(listed), "inactive mounted tab must not clear unread state")
    }
}
