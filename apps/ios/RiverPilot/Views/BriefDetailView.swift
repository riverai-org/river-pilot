import RiverPilotKit
import SwiftUI

/// How a brief that is both reads: as the page its agent laid out, or as text.
enum BriefMode: String, CaseIterable {
    case rich, markdown
}

/// A brief: the page its agent laid out, shut in a sandbox, or its Markdown,
/// with the decisions its thread waits on answered in place. Previous and Next
/// step through the list it was opened from; opening one marks it read.
struct BriefDetailView: View {
    let model: AppModel
    var preloaded: BriefDetail?

    /// The brief on screen: the one opened, then whichever Previous and Next reach.
    @State private var current: DocRef
    /// The way the user chose to read, kept from brief to brief.
    @State private var chosen: BriefMode?
    @State private var error: String?
    @State private var channel = BriefWebChannel()
    /// The decisions the thread was asked to explain, and what is said under each.
    @State private var notes: [String: String] = [:]
    @Environment(\.colorScheme) private var scheme
    @Environment(\.isTabActive) private var isTabActive

    private struct BriefOpenTrigger: Equatable {
        let ref: DocRef
        let active: Bool
    }

    init(model: AppModel, hostId: String, briefId: String, preloaded: BriefDetail? = nil) {
        self.model = model
        self.preloaded = preloaded
        _current = State(initialValue: DocRef(host: hostId, id: briefId))
    }

    private var store: ThreadStore { model.store }
    private var index: DocumentIndex { model.documents }
    private var marks: BriefMarks { model.briefMarks }
    /// What was read before shows at once, and is read again behind it.
    private var detail: BriefDetail? { preloaded ?? index.briefDetail(current) }

    var body: some View {
        let detail = detail
        let listed = listed(detail)
        VStack(spacing: 0) {
            if let detail {
                header(detail)
                content(detail)
            } else if let error {
                Text(error).foregroundStyle(Theme.Palette.error).font(.footnote).padding()
                Spacer(minLength: 0)
            } else {
                ProgressView().padding(.top, 60)
                Spacer(minLength: 0)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.Palette.page)
        .navigationTitle(detail?.title ?? listed?.doc.title ?? "Brief")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar { ToolbarItemGroup(placement: .topBarTrailing) { tools(detail, listed) } }
        .task(id: BriefOpenTrigger(ref: current, active: isTabActive)) {
            guard isTabActive else { return }
            await open()
        }
    }

    // MARK: - Where it is in the list

    /// The briefs Previous and Next step through: the list as Docs showed it, when this one is in it.
    private var order: [DocRef] { index.shownBriefs.contains(current) ? index.shownBriefs : [current] }

    /// The brief as its computer lists it, or as much of that as the brief itself says.
    private func listed(_ detail: BriefDetail?) -> Listed<BriefSummary>? {
        if let listed = index.brief(current) { return listed }
        guard let detail, preloaded == nil else { return nil }
        let summary = BriefSummary(
            id: detail.id, title: detail.title ?? "Brief", summary: detail.summary, threadId: detail.threadId,
            threadTitle: detail.threadTitle, at: detail.at, revision: detail.revision)
        return Listed(host: current.host, owner: current.host, doc: summary, documentId: current.id, at: detail.at)
    }

    private func step(_ by: Int) {
        let order = order
        guard let at = order.firstIndex(of: current), order.indices.contains(at + by) else { return }
        error = nil
        current = order[at + by]
    }

    @ViewBuilder
    private func tools(_ detail: BriefDetail?, _ listed: Listed<BriefSummary>?) -> some View {
        let order = order
        let at = order.firstIndex(of: current) ?? 0
        if order.count > 1 {
            Button("Previous brief", systemImage: "chevron.up") { step(-1) }
                .disabled(at == 0)
                .accessibilityIdentifier("brief-previous")
            Text("\(at + 1) / \(order.count)")
                .font(.footnote.monospacedDigit())
                .foregroundStyle(Theme.Palette.muted)
                .accessibilityIdentifier("brief-position")
                .accessibilityLabel("Brief \(at + 1) of \(order.count)")
            Button("Next brief", systemImage: "chevron.down") { step(1) }
                .disabled(at >= order.count - 1)
                .accessibilityIdentifier("brief-next")
        }
        if let listed {
            let archived = marks.isArchived(listed)
            Menu {
                Button("Mark unread", systemImage: "envelope.badge") { marks.setRead(false, listed) }
                    .disabled(marks.isUnread(listed))
                    .accessibilityIdentifier("brief-mark-unread")
                Button(archived ? "Unarchive" : "Archive", systemImage: archived ? "tray.and.arrow.up" : "archivebox") {
                    marks.setArchived(!archived, listed)
                }
                .accessibilityIdentifier("brief-archive")
                if let thread = detail?.threadId ?? listed.doc.threadId, !thread.isEmpty {
                    Button("Owner thread", systemImage: "arrow.up.right") { openThread(thread) }
                        .accessibilityIdentifier("brief-owner-thread")
                }
            } label: {
                Label("More", systemImage: "ellipsis")
            }
            .accessibilityIdentifier("brief-more")
        }
    }

    private func openThread(_ thread: String) {
        model.push(.thread(ThreadKey(host: current.host, thread: thread)))
    }

    // MARK: - The brief

    private func mode(_ brief: BriefDetail) -> BriefMode {
        guard brief.richHTML != nil else { return .markdown }
        guard brief.markdown != nil else { return .rich }
        return chosen ?? .rich
    }

    /// Where the brief came from, and the choice of how to read one that reads both ways.
    @ViewBuilder
    private func header(_ brief: BriefDetail) -> some View {
        let thread = brief.threadId.flatMap { $0.isEmpty ? nil : $0 }
        let meta = [store.host(current.host)?.name, ISODate.parse(brief.at).map { "Updated \(Theme.shortTime($0))" }].compactMap { $0 }
        VStack(alignment: .leading, spacing: 8) {
            if thread != nil || brief.threadTitle != nil || !meta.isEmpty {
                HStack(spacing: 10) {
                    if thread != nil || brief.threadTitle != nil {
                        OwnerThreadLink(title: brief.threadTitle, action: thread.map { thread in { openThread(thread) } })
                    }
                    Spacer(minLength: 0)
                    if !meta.isEmpty {
                        Text(meta.joined(separator: " · "))
                            .font(.footnote)
                            .foregroundStyle(Theme.Palette.muted)
                            .lineLimit(1)
                            .accessibilityIdentifier("brief-meta")
                    }
                }
            }
            if brief.richHTML != nil, brief.markdown != nil {
                Picker("Read as", selection: Binding(get: { mode(brief) }, set: { chosen = $0 })) {
                    Text("Rich").tag(BriefMode.rich)
                    Text("Markdown").tag(BriefMode.markdown)
                }
                .pickerStyle(.segmented)
                .accessibilityIdentifier("brief-mode")
            }
        }
        .padding(.horizontal, Theme.Metrics.margin)
        .padding(.vertical, 8)
    }

    @ViewBuilder
    private func content(_ brief: BriefDetail) -> some View {
        let decisions = BriefSandbox.decisions(thread: brief.threadId, in: store.host(current.host)?.snapshot?.items ?? [])
        if mode(brief) == .rich, let html = brief.richHTML {
            BriefWebView(
                html: html, decisions: decisions, theme: .current(scheme), channel: channel,
                onMessage: { handle($0, brief) }, onLink: follow)
                // One page a brief: a brief stepped to never shows the last one's.
                .id(current)
                .ignoresSafeArea(.container, edges: .bottom)
        } else {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    if let title = brief.title {
                        Text(title).font(.title2.weight(.bold))
                    }
                    if let summary = brief.summary, !summary.isEmpty {
                        Text(summary)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                    }
                    if let text = brief.markdown {
                        Divider()
                        MarkdownView(text: text)
                    }
                    ForEach(decisions) { item in
                        decision(item)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding()
            }
        }
    }

    /// A question the brief's thread waits on, answered here as in the thread, or sent back to be explained.
    private func decision(_ item: Item) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            QuestionCard(item: item, hostId: current.host, store: store)
            HStack(spacing: 10) {
                Button("Explain") { explain(item.id, item.request?.questions?.first?.question ?? item.text, thread: item.threadId) }
                    .buttonStyle(OutlineButtonStyle())
                    .disabled(notes[item.id] != nil)
                    .accessibilityIdentifier("brief-decision-explain")
                if let note = notes[item.id] {
                    Text(note).font(.footnote).foregroundStyle(Theme.Palette.muted)
                }
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("brief-decision-\(item.id)")
    }

    // MARK: - Acting

    private static let asked = "Asked the thread to explain. Its answer will be there."

    /// What a decision card on the page asked for: the same calls the thread's own card makes.
    private func handle(_ message: BriefSandbox.Message, _ brief: BriefDetail) {
        guard let thread = brief.threadId, !thread.isEmpty else { return }
        let host = current.host
        switch message {
        case .send(let id, let answers):
            Task {
                do {
                    try await store.answer(host: host, threadId: thread, id: id, answers: answers)
                } catch {
                    channel.run(BriefSandbox.failedScript(requestId: id, message: "Could not send your answer: \(error.localizedDescription)"))
                }
            }
        case .ignore(let id):
            Task {
                do {
                    try await store.dismiss(host: host, threadId: thread, id: id)
                } catch {
                    channel.run(BriefSandbox.failedScript(requestId: id, message: "Could not ignore this: \(error.localizedDescription)"))
                }
            }
        case .explain(let id, let question):
            explain(id, question, thread: thread)
            channel.run(BriefSandbox.notedScript(requestId: id, message: Self.asked))
        }
    }

    /// Sends the owning thread an ordinary message asking it to explain the question.
    private func explain(_ id: String, _ question: String, thread: String) {
        store.send(host: current.host, threadId: thread, prompt: BriefSandbox.explainPrompt(question))
        notes[id] = Self.asked
    }

    private func follow(_ link: BriefSandbox.Link) {
        switch link {
        case .thread(let id): openThread(id)
        case .plan(let id): model.push(.plan(hostId: current.host, id: id))
        case .brief(let id): model.push(.brief(hostId: current.host, id: id))
        case .web(let url): UIApplication.shared.open(url)
        }
    }

    /// Opening a brief marks it read when its hosting tab is visible, and reads it again behind what already shows.
    private func open() async {
        await Self.openIfVisible(
            isVisible: { isTabActive },
            preloaded: preloaded,
            current: { current },
            index: index,
            marks: marks,
            store: store,
            setError: { self.error = $0 })
    }

    static func openIfVisible(
        isVisible: @escaping @MainActor () -> Bool,
        preloaded: BriefDetail?,
        current: @escaping @MainActor () -> DocRef,
        index: DocumentIndex,
        marks: BriefMarks,
        store: ThreadStore,
        setError: @escaping @MainActor (String?) -> Void
    ) async {
        guard preloaded == nil, isVisible() else { return }
        let ref = current()
        if let listed = index.brief(ref) { marks.setRead(true, listed) }
        do {
            let brief = try await index.readBrief(ref, store: store)
            guard !Task.isCancelled, isVisible(), ref == current() else { return }
            setError(nil)
            // One that no list held yet is read as of the revision just shown.
            if index.brief(ref) == nil {
                let summary = BriefSummary(
                    id: brief.id, title: brief.title ?? "Brief", summary: brief.summary, threadId: brief.threadId,
                    threadTitle: brief.threadTitle, at: brief.at, revision: brief.revision)
                let fallbackListed = Listed(host: ref.host, owner: ref.host, doc: summary, documentId: ref.id, at: brief.at)
                marks.setRead(true, fallbackListed)
            }
        } catch {
            guard !Task.isCancelled, isVisible(), ref == current() else { return }
            setError("Could not load brief: \(error.localizedDescription)")
        }
    }
}
