import RiverPilotKit
import SwiftUI

/// A thread as one row: its mark, title, a line, and a time or a chevron.
struct FleetRow: View {
    let thread: FleetThread
    let detail: String
    var time: Date?
    var chevron = false
    var twoLines = false
    var plain = false

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            StatusMark(mark: ThreadMark(
                status: thread.thread.status, unread: thread.thread.unread,
                needsYou: thread.state == .needsYou, compacting: thread.thread.compacting == true))
                .padding(.top, 2)
            VStack(alignment: .leading, spacing: 2) {
                Text(thread.thread.title.isEmpty ? "Untitled" : thread.thread.title)
                    .font(thread.thread.unread ? Theme.Typeface.rowTitleUnread : Theme.Typeface.rowTitle)
                    .foregroundStyle(.primary)
                    .lineLimit(2)
                    .multilineTextAlignment(.leading)
                if !detail.isEmpty {
                    InlineText(detail)
                        .font(Theme.Typeface.detail)
                        .foregroundStyle(Theme.Palette.muted)
                        .lineLimit(twoLines ? 2 : 1)
                        .multilineTextAlignment(.leading)
                }
            }
            Spacer(minLength: 8)
            if let time {
                Text(Theme.shortTime(time)).font(.footnote).foregroundStyle(Theme.Palette.subtle).monospacedDigit()
            } else if chevron {
                Image(systemName: "chevron.right").font(.footnote.weight(.semibold)).foregroundStyle(Theme.Palette.subtle).padding(.top, 3)
            }
        }
        .padding(.horizontal, plain ? 2 : 14)
        .padding(.vertical, 12)
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }
}

/// A recorded result as a row: the thread, the result's first sentences, the time.
struct ResultRow: View {
    let entry: HistoryEntry

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            StatusMark(mark: ThreadMark(status: .idle, unread: false)).padding(.top, 2)
            VStack(alignment: .leading, spacing: 2) {
                Text(entry.threadTitle.isEmpty ? "Untitled" : entry.threadTitle).font(Theme.Typeface.rowTitle).foregroundStyle(.primary).lineLimit(1)
                InlineText(entry.summary).font(Theme.Typeface.detail).foregroundStyle(Theme.Palette.muted).lineLimit(2)
            }
            Spacer(minLength: 8)
            if let date = entry.date {
                Text(Theme.shortTime(date)).font(.footnote).foregroundStyle(Theme.Palette.subtle).monospacedDigit()
            }
        }
        .padding(.horizontal, 2)
        .padding(.vertical, 12)
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }
}

/// The hairline between two rows, from under the title.
struct RowDivider: View {
    let first: Bool
    var inset: CGFloat = 40

    var body: some View {
        if !first {
            Rectangle().fill(Theme.Palette.border).frame(height: 0.5).padding(.leading, inset)
        }
    }
}
