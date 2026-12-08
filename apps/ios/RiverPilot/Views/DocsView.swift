import RiverPilotKit
import SwiftUI

/// Read-only Plans & Briefs: a segmented list that fetches from the host
/// on appear, and detail views that render Markdown.
struct DocsView: View {
    let model: AppModel
    var hostId: String?
    var preloadedPlans: [PlanSummary]?
    var preloadedBriefs: [BriefSummary]?

    @State private var segment = DocSegment.plans
    @State private var plans: [PlanSummary] = []
    @State private var briefs: [BriefSummary] = []
    @State private var loading = false
    @State private var error: String?

    private var store: ThreadStore { model.store }
    private var resolvedHost: String? { hostId ?? model.selectedHost?.id }

    var body: some View {
        let host = resolvedHost.flatMap { store.host($0) }
        let supported = preloadedPlans != nil || host?.snapshot?.capabilities?.documents == true
        let waiting = preloadedPlans == nil && resolvedHost != nil && host?.snapshot == nil
        VStack(spacing: 0) {
            if supported {
                list
            } else if waiting {
                ContentUnavailableView("Loading…", systemImage: "clock",
                    description: Text("Waiting for your computer to respond."))
            } else if resolvedHost != nil {
                ContentUnavailableView("Update your computer", systemImage: "arrow.clockwise",
                    description: Text("Plans & Briefs require a newer River Pilot on your computer."))
            } else {
                ContentUnavailableView("No computer connected", systemImage: "desktopcomputer",
                    description: Text("Connect to a River Pilot to see its plans and briefs."))
            }
        }
        .background(Theme.Palette.page)
        .navigationTitle("Docs")
        .navigationBarTitleDisplayMode(.inline)
        .onAppear { refresh() }
        .onChange(of: resolvedHost) { _, _ in refresh() }
        .refreshable { refresh() }
    }

    private var list: some View {
        List {
            Picker("", selection: $segment) {
                Text("Plans").tag(DocSegment.plans)
                Text("Briefs").tag(DocSegment.briefs)
            }
            .pickerStyle(.segmented)
            .listRowBackground(Color.clear)
            .listRowSeparator(.hidden)
            .padding(.vertical, 4)
            if loading && plans.isEmpty && briefs.isEmpty {
                HStack {
                    ProgressView()
                    Text("Loading…").foregroundStyle(.secondary)
                }
                .listRowBackground(Color.clear)
                .listRowSeparator(.hidden)
            }
            if let error {
                Text(error).foregroundStyle(Theme.Palette.error).font(.footnote)
                    .listRowBackground(Color.clear)
            }
            switch segment {
            case .plans:
                if plans.isEmpty && !loading {
                    Text("No plans").foregroundStyle(.secondary).listRowBackground(Color.clear)
                }
                ForEach(plans) { plan in
                    Button {
                        if let host = resolvedHost {
                            model.push(.plan(hostId: host, id: plan.id))
                        }
                    } label: {
                        PlanRow(plan: plan)
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("plan-\(plan.id)")
                }
            case .briefs:
                if briefs.isEmpty && !loading {
                    Text("No briefs").foregroundStyle(.secondary).listRowBackground(Color.clear)
                }
                ForEach(briefs) { brief in
                    Button {
                        if let host = resolvedHost {
                            model.push(.brief(hostId: host, id: brief.id))
                        }
                    } label: {
                        BriefRow(brief: brief)
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("brief-\(brief.id)")
                }
            }
        }
        .listStyle(.insetGrouped)
        .scrollContentBackground(.hidden)
        .safeAreaPadding(.bottom, 80)
    }

    private func refresh() {
        if let preloadedPlans {
            plans = preloadedPlans
            briefs = preloadedBriefs ?? []
            return
        }
        guard let host = resolvedHost else { return }
        loading = true
        error = nil
        plans = []
        briefs = []
        Task {
            do {
                let plansResult = try await store.call(host: host, "plans")
                guard resolvedHost == host else { return }
                var decoded = ((try? plansResult.decode([PlanSummary].self)) ?? decodePlans(plansResult))
                    .filter { $0.kind == "plan" || $0.kind == nil }
                if case .object(let obj) = plansResult {
                    var threadIndex: [String: String] = [:]
                    if case .array(let arr) = obj["threads"] {
                        for t in arr {
                            if let id = t["id"]?.stringValue, let title = t["title"]?.stringValue {
                                threadIndex[id] = title
                            }
                        }
                    } else if case .object(let dict) = obj["threads"] {
                        for (id, val) in dict {
                            threadIndex[id] = val.stringValue ?? val["title"]?.stringValue ?? ""
                        }
                    }
                    for i in decoded.indices {
                        if decoded[i].threadTitle == nil, let tid = decoded[i].threadId,
                           let title = threadIndex[tid] {
                            decoded[i].threadTitle = title
                        }
                    }
                }
                plans = decoded
                let briefsResult = try await store.call(host: host, "read_brief", args: [:])
                guard resolvedHost == host else { return }
                briefs = decodeBriefs(briefsResult)
            } catch {
                guard resolvedHost == host else { return }
                self.error = "Could not load: \(error.localizedDescription)"
            }
            loading = false
        }
    }
}

enum DocSegment: String, CaseIterable {
    case plans, briefs
}

struct PlanSummary: Codable, Identifiable, Hashable {
    var id: String
    var title: String
    var state: String?
    var threadId: String?
    var threadTitle: String?
    var summary: String?
    var kind: String?
}

struct BriefSummary: Codable, Identifiable, Hashable {
    var id: String
    var title: String
    var summary: String?
    var threadId: String?
    var threadTitle: String?
}

struct PlanDetail: Codable {
    var id: String
    var title: String?
    var summary: String?
    var text: String?
    var state: String?
    var threadId: String?
    var threadTitle: String?
    var todos: [PlanTask]?
    var kind: String?
}

struct PlanTask: Codable, Identifiable, Hashable {
    var id: String
    var content: String
    var status: String?
}

struct BriefDetail: Codable {
    var id: String
    var title: String?
    var summary: String?
    var text: String?
    var threadId: String?
    var threadTitle: String?
}

private func decodePlans(_ value: JSONValue) -> [PlanSummary] {
    guard case .array(let items) = value else {
        if case .object(let obj) = value, case .array(let items) = obj["plans"] ?? obj["items"] ?? .null {
            return items.compactMap { decodePlanSummary($0) }
        }
        return []
    }
    return items.compactMap { decodePlanSummary($0) }
}

private func decodePlanSummary(_ value: JSONValue) -> PlanSummary? {
    guard case .object(let obj) = value,
          let id = obj["id"]?.stringValue else { return nil }
    return PlanSummary(
        id: id,
        title: obj["title"]?.stringValue ?? obj["name"]?.stringValue ?? "Untitled",
        state: obj["state"]?.stringValue,
        threadId: obj["threadId"]?.stringValue,
        threadTitle: obj["threadTitle"]?.stringValue,
        summary: obj["summary"]?.stringValue ?? obj["overview"]?.stringValue,
        kind: obj["kind"]?.stringValue)
}

private func decodeBriefs(_ value: JSONValue) -> [BriefSummary] {
    let items: [JSONValue]
    if case .array(let arr) = value {
        items = arr
    } else if case .object(let obj) = value, case .array(let arr) = obj["briefs"] ?? .null {
        items = arr
    } else {
        return []
    }
    return items.compactMap { item -> BriefSummary? in
        guard case .object(let obj) = item,
              let id = obj["id"]?.stringValue else { return nil }
        return BriefSummary(
            id: id,
            title: obj["title"]?.stringValue ?? "Untitled",
            summary: obj["summary"]?.stringValue,
            threadId: obj["threadId"]?.stringValue,
            threadTitle: obj["threadTitle"]?.stringValue)
    }
}

private struct PlanRow: View {
    let plan: PlanSummary

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 6) {
                Image(systemName: plan.state == "completed" ? "checkmark.circle.fill" : "circle")
                    .font(.footnote)
                    .foregroundStyle(plan.state == "completed" ? Theme.Palette.success : Theme.Palette.muted)
                Text(plan.title)
                    .font(.subheadline.weight(.medium))
                    .lineLimit(2)
            }
            if let thread = plan.threadTitle {
                Text(thread)
                    .font(.caption)
                    .foregroundStyle(Theme.Palette.muted)
                    .lineLimit(1)
            }
        }
        .padding(.vertical, 4)
        .contentShape(Rectangle())
    }
}

private struct BriefRow: View {
    let brief: BriefSummary

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(brief.title)
                .font(.subheadline.weight(.medium))
                .lineLimit(2)
            if let summary = brief.summary, !summary.isEmpty {
                Text(summary)
                    .font(.caption)
                    .foregroundStyle(Theme.Palette.muted)
                    .lineLimit(2)
            }
        }
        .padding(.vertical, 4)
        .contentShape(Rectangle())
    }
}

struct PlanDetailView: View {
    let model: AppModel
    let hostId: String
    let planId: String
    var preloaded: PlanDetail?

    @State private var detail: PlanDetail?
    @State private var loading = true
    @State private var error: String?

    var body: some View {
        ScrollView {
            if loading {
                ProgressView().padding()
            } else if let error {
                Text(error).foregroundStyle(Theme.Palette.error).padding()
            } else if let detail {
                planContent(detail)
            }
        }
        .background(Theme.Palette.page)
        .navigationTitle(detail?.title ?? "Plan")
        .navigationBarTitleDisplayMode(.inline)
        .onAppear {
            if let preloaded {
                detail = preloaded
                loading = false
            } else {
                load()
            }
        }
    }

    @ViewBuilder
    private func planContent(_ plan: PlanDetail) -> some View {
        VStack(alignment: .leading, spacing: 16) {
            if let title = plan.title {
                Text(title).font(.title2.weight(.bold))
            }
            if let state = plan.state {
                Text(state.capitalized)
                    .font(.caption.weight(.semibold))
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .background(state == "completed" ? Theme.Palette.success.opacity(0.15) : Color.primary.opacity(0.07), in: Capsule())
            }
            if let summary = plan.summary, !summary.isEmpty {
                MarkdownView(text: summary)
            }
            if let todos = plan.todos, !todos.isEmpty {
                VStack(alignment: .leading, spacing: 8) {
                    Text("Tasks").font(.headline)
                    ForEach(todos) { task in
                        HStack(alignment: .top, spacing: 8) {
                            Image(systemName: taskIcon(task.status))
                                .font(.footnote)
                                .foregroundStyle(taskColor(task.status))
                                .frame(width: 16)
                            Text(task.content)
                                .font(.subheadline)
                                .strikethrough(task.status == "cancelled")
                                .foregroundStyle(task.status == "cancelled" ? .secondary : .primary)
                        }
                    }
                }
            }
            if let text = plan.text, !text.isEmpty {
                Divider()
                MarkdownView(text: text)
            }
        }
        .padding()
    }

    private func taskIcon(_ status: String?) -> String {
        switch status {
        case "completed": "checkmark.circle.fill"
        case "in_progress": "circle.dotted.circle"
        case "cancelled": "xmark.circle"
        default: "circle"
        }
    }

    private func taskColor(_ status: String?) -> Color {
        switch status {
        case "completed": Theme.Palette.success
        case "in_progress": Theme.Palette.accent
        case "cancelled": Theme.Palette.muted
        default: Theme.Palette.muted
        }
    }

    private func load() {
        loading = true
        Task {
            do {
                let result = try await model.store.call(host: hostId, "plan", args: ["id": .string(planId)])
                detail = try result.decode(PlanDetail.self)
            } catch {
                self.error = "Could not load plan: \(error.localizedDescription)"
            }
            loading = false
        }
    }
}

struct BriefDetailView: View {
    let model: AppModel
    let hostId: String
    let briefId: String
    var preloaded: BriefDetail?

    @State private var detail: BriefDetail?
    @State private var loading = true
    @State private var error: String?

    var body: some View {
        ScrollView {
            if loading {
                ProgressView().padding()
            } else if let error {
                Text(error).foregroundStyle(Theme.Palette.error).padding()
            } else if let detail {
                briefContent(detail)
            }
        }
        .background(Theme.Palette.page)
        .navigationTitle(detail?.title ?? "Brief")
        .navigationBarTitleDisplayMode(.inline)
        .onAppear {
            if let preloaded {
                detail = preloaded
                loading = false
            } else {
                load()
            }
        }
    }

    @ViewBuilder
    private func briefContent(_ brief: BriefDetail) -> some View {
        VStack(alignment: .leading, spacing: 16) {
            if let title = brief.title {
                Text(title).font(.title2.weight(.bold))
            }
            if let summary = brief.summary, !summary.isEmpty {
                Text(summary)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }
            if let text = brief.text, !text.isEmpty {
                Divider()
                MarkdownView(text: text)
            }
        }
        .padding()
    }

    private func load() {
        loading = true
        Task {
            do {
                let result = try await model.store.call(host: hostId, "read_brief", args: ["id": .string(briefId)])
                detail = try result.decode(BriefDetail.self)
            } catch {
                self.error = "Could not load brief: \(error.localizedDescription)"
            }
            loading = false
        }
    }
}
