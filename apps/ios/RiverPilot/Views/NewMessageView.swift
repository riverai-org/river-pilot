import RiverPilotKit
import SwiftUI

/// A message from any root page: by default the first message of a new
/// thread on the Mac shown, in a warp when one is picked; or, once a
/// thread is picked, a message to it. The thread opens once it is sent.
struct NewMessageView: View {
    let model: AppModel
    @Environment(\.dismiss) private var dismiss
    @AppStorage("sidebarOrderingHost") private var orderingHost = ""
    @State private var recipient: FleetThread?
    @State private var chosenWarp: Warp?
    @State private var draft = ""
    @State private var starting = false
    @State private var failed = false
    /// The last attempt to start a thread. A retry of the same text and warp
    /// reuses its IDs, so it finishes that thread; an edit is a new thread.
    @State private var attempt: NewThreadAttempt?
    @FocusState private var focused: Bool

    /// The Mac a new thread starts on: the one the root pages show.
    private var host: HostState? {
        let hosts = model.store.hosts.sorted { $0.id < $1.id }
        return hosts.first { $0.id == orderingHost } ?? hosts.first
    }

    /// The shown Mac starts threads the phone asks for.
    private var canStart: Bool { host?.snapshot?.capabilities?.newThreads == true && host?.online == true }

    /// The shown Mac's warps, in its sidebar's order.
    private var warps: [Warp] {
        guard let host else { return [] }
        return WarpArrangement(
            hostId: host.id, placement: .active,
            sections: ThreadGrouping.byWarp(hosts: model.store.hosts, orderingHost: host.id, placement: .active)
        ).warps
    }

    var body: some View {
        let threads = Fleet.threads(hosts: model.store.hosts).sorted { lhs, rhs in
            if lhs.state != rhs.state { return lhs.state < rhs.state }
            return (lhs.thread.lastUsedAt ?? "") > (rhs.thread.lastUsedAt ?? "")
        }
        NavigationStack {
            VStack(spacing: 0) {
                HStack(spacing: 10) {
                    Text("To").foregroundStyle(Theme.Palette.muted)
                    if let recipient {
                        Button { self.recipient = nil } label: {
                            HStack(spacing: 6) {
                                StatusMark(mark: recipient.mark).scaleEffect(0.85)
                                Text(recipient.thread.title.isEmpty ? "Untitled" : recipient.thread.title).lineLimit(1)
                                Image(systemName: "xmark").font(.caption2.weight(.bold)).foregroundStyle(Theme.Palette.subtle)
                            }
                            .font(.subheadline.weight(.semibold))
                            .padding(.leading, 6)
                            .padding(.trailing, 10)
                            .frame(height: 32)
                            .background(Theme.Palette.surface, in: Capsule())
                        }
                        .buttonStyle(.plain)
                        .disabled(starting)
                        .accessibilityLabel("To \(recipient.thread.title). Remove")
                    } else if canStart {
                        Text("New thread").font(.subheadline.weight(.semibold))
                            .accessibilityIdentifier("new-thread")
                    } else {
                        Text("Choose a thread").foregroundStyle(Theme.Palette.subtle)
                    }
                    Spacer(minLength: 0)
                }
                .padding(.horizontal, Theme.Metrics.margin)
                .frame(minHeight: 48)
                Rectangle().fill(Theme.Palette.border).frame(height: 0.5)
                if recipient == nil, canStart {
                    warpRow
                    Rectangle().fill(Theme.Palette.border).frame(height: 0.5)
                }
                ScrollView {
                    VStack(alignment: .leading, spacing: 0) {
                        SectionLabel(title: recipient == nil && !canStart ? "Send to" : "Or send to")
                            .padding(.top, 18)
                        if threads.isEmpty {
                            Text("Threads you start on your computer appear here.")
                                .font(.subheadline).foregroundStyle(Theme.Palette.muted)
                        }
                        ForEach(threads) { thread in
                            RowDivider(first: thread.id == threads.first?.id, inset: 26)
                            Button {
                                recipient = thread
                                focused = true
                            } label: {
                                HStack {
                                    FleetRow(thread: thread, detail: detail(thread), plain: true)
                                    if recipient?.id == thread.id {
                                        Image(systemName: "checkmark").font(.footnote.weight(.bold))
                                    }
                                }
                            }
                            .buttonStyle(.plain)
                            .disabled(starting)
                            .accessibilityAddTraits(recipient?.id == thread.id ? .isSelected : [])
                        }
                    }
                    .padding(.horizontal, Theme.Metrics.margin)
                }
                .scrollDismissesKeyboard(.interactively)
                if failed {
                    Text("The thread was not started. Check the connection and try again.")
                        .font(.footnote).foregroundStyle(Theme.Palette.error)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, Theme.Metrics.margin)
                }
                box
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
            }
            .background(Theme.Palette.page)
            .navigationTitle("New message")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    // A thread being started cannot be called back, so the sheet stays until the Mac answers.
                    Button("Cancel") { dismiss() }
                        .disabled(starting)
                }
            }
        }
        .interactiveDismissDisabled(starting)
    }

    /// Which warp a new thread joins; it works in that warp's folder.
    private var warpRow: some View {
        HStack(spacing: 10) {
            Text("In").foregroundStyle(Theme.Palette.muted)
            Menu {
                Button("No warp") { chosenWarp = nil }
                ForEach(warps) { warp in
                    Button(warp.name) { chosenWarp = warp }
                }
            } label: {
                HStack(spacing: 6) {
                    if let chosenWarp {
                        Circle().fill(Theme.Palette.warp(chosenWarp.color)).frame(width: 8, height: 8)
                    }
                    Text(chosenWarp?.name ?? "No warp").lineLimit(1)
                    Image(systemName: "chevron.up.chevron.down").font(.caption2.weight(.semibold))
                        .foregroundStyle(Theme.Palette.subtle)
                }
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(.primary)
            }
            .disabled(starting)
            .accessibilityLabel("Warp")
            .accessibilityValue(chosenWarp?.name ?? "No warp")
            .accessibilityIdentifier("new-thread-chosenWarp")
            Spacer(minLength: 0)
        }
        .padding(.horizontal, Theme.Metrics.margin)
        .frame(minHeight: 44)
    }

    private func start(_ text: String) {
        guard let host, !starting else { return }
        let next = NewThreadAttempt(text: text, warp: chosenWarp?.id)
        let current = attempt.flatMap { $0.matches(next) ? $0 : nil } ?? next
        attempt = current
        starting = true
        failed = false
        Task {
            do {
                let key = try await model.store.startThread(
                    host: host.id, id: current.id, request: current.request, prompt: current.text, warp: current.warp)
                dismiss()
                model.open(host: key.host, thread: key.thread)
            } catch {
                failed = true
                starting = false
            }
        }
    }

    private var box: some View {
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        let sendable = !starting
            && (recipient.map { model.store.host($0.hostId)?.online == true || model.store.queuesSends($0.key) } ?? canStart)
        let placeholder = recipient != nil ? "Message…" : canStart ? "What should the new thread do?" : "Choose a thread, then type"
        return HStack(alignment: .bottom, spacing: 4) {
            TextField(placeholder, text: $draft, axis: .vertical)
                .lineLimit(1...8)
                .padding(.vertical, 8)
                .padding(.leading, 12)
                .frame(minHeight: 40)
                .focused($focused)
                .disabled(starting)
                .accessibilityIdentifier("new-message-text")
            Button {
                guard !text.isEmpty, !starting else { return }
                guard let recipient else { return start(text) }
                model.store.send(host: recipient.hostId, threadId: recipient.thread.id, prompt: text, delivery: recipient.thread.sendDelivery)
                dismiss()
                model.open(host: recipient.hostId, thread: recipient.thread.id)
            } label: {
                let ready = !text.isEmpty && sendable
                ZStack {
                    if starting {
                        ProgressView().tint(Theme.Palette.page)
                    } else {
                        Image(systemName: "arrow.up").font(.system(size: 16, weight: .bold))
                    }
                }
                .foregroundStyle(ready || starting ? Theme.Palette.page : Theme.Palette.subtle)
                .frame(width: 40, height: 40)
                .background(ready || starting ? Theme.Palette.accent : Color.primary.opacity(0.07), in: Circle())
            }
            .buttonStyle(.plain)
            .disabled(text.isEmpty || !sendable)
            .accessibilityLabel("Send")
            .accessibilityIdentifier("new-message-send")
        }
        .padding(5)
        .background(Theme.Palette.card, in: RoundedRectangle(cornerRadius: 25, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 25, style: .continuous).stroke(Theme.Palette.border, lineWidth: 0.5))
    }

    private func detail(_ thread: FleetThread) -> String {
        [thread.warpName, thread.activity.label, model.store.hosts.count > 1 ? thread.hostName : nil].compactMap { $0 }.joined(separator: " · ")
    }
}

/// One attempt to start a thread: its IDs and exactly what it sends.
struct NewThreadAttempt: Equatable {
    let id = UUID().uuidString.lowercased()
    let request = UUID().uuidString.lowercased()
    let text: String
    let warp: String?

    func matches(_ other: NewThreadAttempt) -> Bool { text == other.text && warp == other.warp }
}
