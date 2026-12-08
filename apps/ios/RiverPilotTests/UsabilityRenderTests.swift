import RiverPilotKit
import SwiftUI
import Testing

@testable import RiverPilot

@MainActor
struct UsabilityRenderTests {
    private let model = AppModel(
        keys: InMemoryDeviceKeyStore(), pairings: InMemoryDirectPairingStore(), transportKeys: InMemoryTransportKeyStore(),
        removals: InMemoryPendingRemovalStore())

    @Test func rendersSyncStates() throws {
        try RenderPreview.write("sync-states") {
            VStack(alignment: .leading, spacing: 16) {
                ThreadTitle(
                    thread: RiverPilotThread(id: "a", title: "Refund rounding bug", lastUsedAt: Date().ISO8601Format(), status: .idle),
                    state: .quiet, project: "Payments")
                ThreadTitle(
                    thread: RiverPilotThread(id: "b", title: "Profile cold start", lastUsedAt: Date().ISO8601Format(), status: .running, runningTools: ["bash"]),
                    state: .working, project: "Infra", syncLabel: "Syncing · 42 behind")
                ThreadTitle(
                    thread: RiverPilotThread(id: "c", title: "Reconcile ledger exports", lastUsedAt: Date().ISO8601Format(), status: .idle),
                    state: .quiet, project: nil, syncLabel: "Resyncing…")
                ThreadTitle(
                    thread: RiverPilotThread(id: "d", title: "Deploy canary", lastUsedAt: Date().ISO8601Format(), status: .failed),
                    state: .stopped, project: "Release", syncLabel: "Sync error")
            }
            .padding()
        }
    }

    @Test func rendersSyncBanner() throws {
        try RenderPreview.write("sync-banner") {
            SyncBanner(store: model.store, host: nil)
        }
    }

    @Test func rendersDocsView() throws {
        let plans = [
            PlanSummary(id: "1", title: "Migrate payment ledger", state: "active", threadId: "t1", threadTitle: "Reconcile ledger exports"),
            PlanSummary(id: "2", title: "Refund rounding fix", state: "completed", threadId: "t2", threadTitle: "Refund rounding bug", kind: "plan"),
        ]
        let briefs = [
            BriefSummary(id: "3", title: "Weekly infrastructure review", summary: "Three nodes replaced, canary passed."),
            BriefSummary(id: "4", title: "Payment API migration status", summary: "Phase 1 complete. Phase 2 blocked on ledger reconciliation."),
        ]
        try RenderPreview.write("docs-view") {
            DocsView(model: model, preloadedPlans: plans, preloadedBriefs: briefs)
                .frame(height: 480)
        }
    }

    @Test func rendersPlanDetail() throws {
        let detail = PlanDetail(
            id: "1",
            title: "Migrate payment ledger",
            summary: "Move the ledger from Postgres to the new event store, keeping sub-cent precision.",
            text: "The migration copies rows in batches of 1000, verifying checksums after each batch.",
            state: "active",
            threadTitle: "Reconcile ledger exports",
            todos: [
                PlanTask(id: "1", content: "Add migration script", status: "completed"),
                PlanTask(id: "2", content: "Run on staging", status: "in_progress"),
                PlanTask(id: "3", content: "Deploy to production", status: "pending"),
                PlanTask(id: "4", content: "Old approach (dropped)", status: "cancelled"),
            ])
        try RenderPreview.write("docs-plan-detail") {
            PlanDetailView(model: model, hostId: "h", planId: "p", preloaded: detail)
                .frame(height: 600)
        }
    }

    @Test func rendersBriefDetail() throws {
        let detail = BriefDetail(
            id: "3",
            title: "Weekly infrastructure review",
            summary: "Three nodes replaced, canary passed.",
            text: """
            ## Summary

            Replaced three degraded nodes in region-west. The release canary ran for 45 minutes \
            with zero errors. GPU utilization is back to 94%.
            """)
        try RenderPreview.write("docs-brief-detail") {
            BriefDetailView(model: model, hostId: "h", briefId: "b", preloaded: detail)
                .frame(height: 400)
        }
    }
}
