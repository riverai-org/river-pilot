import RiverPilotKit
import SwiftUI

struct TranscriptWorkView: View {
    let model: AppModel
    let key: ThreadKey
    let workID: String
    let itemIDs: [String]
    @Environment(\.dismiss) private var dismiss
    @State private var visibleItemID: String?

    var body: some View {
        let transcript = model.store.transcript(key)
        let entry = transcript.entries.first { $0.id == transcript.scrollAnchor?.entryID } ?? transcript.entries.first { entry in
            if entry.id == "work-\(workID)" { return true }
            if case .work(_, let current, _) = entry, let first = itemIDs.first { return current.contains(first) }
            return false
        }
        let ids: Set<String> = {
            guard let entry else { return Set(itemIDs) }
            switch entry {
            case .work(_, let current, _): return Set(current)
            case .item(let item): return [item.id]
            }
        }()
        let items = transcript.items.filter { ids.contains($0.id) }
        let titles = model.store.host(key.host)?.snapshot?.titles ?? [:]

        ScrollView {
            LazyVStack(alignment: .leading, spacing: 14) {
                ForEach(items) { item in
                    WorkItemRow(
                        item: item, hostId: key.host, store: model.store,
                        fromTitle: item.from.flatMap { titles[$0] },
                        onOpenThread: {
                            dismiss()
                            model.open(host: key.host, thread: $0)
                        })
                        .id(item.id)
                }
            }
            .scrollTargetLayout()
            .padding(16)
        }
        .scrollPosition(id: $visibleItemID, anchor: .top)
        .onAppear { visibleItemID = transcript.scrollAnchor?.itemID ?? items.first?.id }
        .onChange(of: visibleItemID) { _, itemID in
            if let itemID, let entry {
                model.store.setTranscriptAnchor(key, entryID: entry.id, itemID: itemID)
            }
        }
        .onChange(of: transcript.scrollAnchor) { _, anchor in
            if let anchor { visibleItemID = anchor.itemID }
        }
        .background(Theme.Palette.card)
        .navigationTitle(WorkSummary(items: items).title)
        .navigationBarTitleDisplayMode(.inline)
        .accessibilityIdentifier("work-details")
    }
}

struct WorkItemRow: View {
    let item: Item
    let hostId: String
    let store: ThreadStore
    let fromTitle: String?
    let onOpenThread: (String) -> Void

    var body: some View {
        Group {
            if item.kind == .tool, let tool = item.tool {
                ToolRow(summary: ToolSummary(tool, state: item.state))
            } else {
                VStack(alignment: .leading, spacing: 6) {
                    Text(item.kind.rawValue.capitalized)
                        .font(Theme.Typeface.label)
                        .textCase(.uppercase)
                        .tracking(1.2)
                        .foregroundStyle(Theme.Palette.muted)
                    MessageView(item: item, hostId: hostId, store: store, fromTitle: fromTitle, onOpenThread: onOpenThread)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityIdentifier("work-detail-\(item.id)")
    }
}

/// A tool call as one line, what it did; a tap shows its arguments and output.
struct ToolRow: View {
    let summary: ToolSummary
    @State var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Button {
                expanded.toggle()
            } label: {
                HStack(spacing: 10) {
                    Image(systemName: Self.symbol(ToolKind(summary.tool.name)))
                        .font(.subheadline)
                        .foregroundStyle(Theme.Palette.muted)
                        .frame(width: 20)
                    Text("\(Text(summary.verb)) \(Text(summary.object).font(Theme.Typeface.codeSmall).foregroundStyle(Theme.Palette.muted))")
                        .lineLimit(1)
                    Spacer(minLength: 0)
                    Image(systemName: "chevron.down")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(Theme.Palette.subtle)
                        .rotationEffect(.degrees(expanded ? 180 : 0))
                }
                .font(.subheadline)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityValue(expanded ? "Expanded" : "Collapsed")
            .accessibilityLabel(summary.title)
            if expanded {
                ForEach(summary.fields, id: \.name) { field in
                    ToolText(label: field.name, text: field.value)
                }
                if let output = summary.output {
                    ToolText(label: "output", text: output)
                }
            }
        }
    }

    static func symbol(_ kind: ToolKind) -> String {
        switch kind {
        case .command: "terminal"
        case .edit: "pencil"
        case .read: "doc.text"
        case .search: "magnifyingglass"
        case .web: "globe"
        case .delegate: "arrow.triangle.branch"
        case .plan: "list.bullet"
        case .pullRequest: "arrow.triangle.pull"
        case .other: "wrench.and.screwdriver"
        }
    }
}

private struct ToolText: View {
    let label: String
    let text: String
    @State private var all = false

    var body: some View {
        let cut = all ? nil : ToolSummary.cut(text)
        VStack(alignment: .leading, spacing: 4) {
            Text(label).font(.caption2.weight(.semibold)).foregroundStyle(.secondary)
            Text(cut ?? text)
                .font(Theme.Typeface.codeSmall)
                .textSelection(.enabled)
            if cut != nil {
                Button("Show all") { all = true }.font(.caption)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(10)
        .background(Theme.Palette.surface)
        .clipShape(Theme.shape(Theme.Radius.block))
    }
}
