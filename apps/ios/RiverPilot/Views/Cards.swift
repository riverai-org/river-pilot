import RiverPilotKit
import SwiftUI

/// Where a request card sits: docked above a thread's message box, in a
/// sheet that shows a long question whole, or in a transcript.
enum RequestPlacement {
    case docked, sheet, transcript
}

/// A pending question, answered where it sits. Several questions go one at
/// a time, their progress on a thin bar. A question's options are rows of
/// one list, and a written answer is the list's last row. Skip leaves the
/// shown question unanswered, as the desktop's does: the agent leaves that
/// part undone and carries on.
struct QuestionCard: View {
    let item: Item
    let hostId: String
    let store: ThreadStore
    var placement = RequestPlacement.transcript
    /// The answers so far; the thread owns them while the card is docked, so
    /// a message typed in the box can answer too.
    @Binding var answers: [String: Answer]
    /// What the thread's message box holds while a question is docked. With
    /// one question it is that question's written answer, wherever it is
    /// edited (the box, or the card's field in the expanded sheet), and the
    /// card's Answer sends it with the chosen option, as the box does.
    @Binding var written: String
    private let sharesBox: Bool
    private let onClearWritten: ((String) -> Void)?
    @State private var sending = false
    @State private var failed = false
    @State private var typing: Set<String> = []
    @State private var reading = false
    @State private var tall = false
    /// The question shown, when there are several.
    @State private var step: Int
    @FocusState private var writing: String?

    init(
        item: Item, hostId: String, store: ThreadStore, placement: RequestPlacement = .transcript,
        answers: Binding<[String: Answer]>? = nil, written: Binding<String>? = nil,
        onClearWritten: ((String) -> Void)? = nil, step: Int = 0
    ) {
        self.item = item
        self.hostId = hostId
        self.store = store
        self.placement = placement
        _answers = answers ?? Binding.constant([:])
        _written = written ?? Binding.constant("")
        sharesBox = written != nil
        self.onClearWritten = onClearWritten
        _local = State(initialValue: [:])
        _step = State(initialValue: step)
        owned = answers == nil
    }

    @State private var local: [String: Answer]
    private let owned: Bool

    private var current: [String: Answer] { owned ? local : answers }

    /// The box's text is the single question's written answer.
    private var boxAnswers: Bool { sharesBox && questions.count == 1 }

    /// The answers as they would be sent: with one question, its written
    /// answer is the box's text, unless the question is skipped.
    private var outgoing: [String: Answer] {
        var answers = current
        let text = written.trimmingCharacters(in: .whitespacesAndNewlines)
        if boxAnswers, let question = questions.first, !text.isEmpty {
            answers[question.id] = (answers[question.id] ?? Answer()).written(text)
        }
        return answers
    }
    private var shared: Binding<[String: Answer]> {
        Binding(get: { current }, set: { new in if owned { local = new } else { answers = new } })
    }
    private func set(_ id: String, _ answer: Answer) {
        if owned { local[id] = answer } else { answers[id] = answer }
    }

    private var questions: [Question] { item.request?.questions ?? [] }
    /// The question on screen: the one at `step`, or the last.
    private var shown: Int { min(step, max(questions.count - 1, 0)) }

    /// Answered or skipped.
    private static func settled(_ answer: Answer?) -> Bool {
        answer?.isComplete == true || answer?.skipped == true
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            if placement == .docked { dockedHeading }
            if item.state != .pending {
                resolved
            } else if questions.indices.contains(shown) {
                let question = questions[shown]
                if questions.count > 1 { progress }
                questionBody(question)
                if failed {
                    Text("Your answer was not sent. Check the connection and try again.")
                        .font(.footnote).foregroundStyle(Theme.Palette.error)
                }
                actions(question)
            }
        }
        .padding(placement == .sheet ? Theme.Metrics.margin : placement == .transcript ? 14 : 16)
        .background {
            if placement != .sheet {
                Theme.shape(Theme.Radius.card).fill(background)
                Theme.shape(Theme.Radius.card).stroke(Theme.Palette.border, lineWidth: 0.5)
            }
        }
        .disabled(sending)
        .sheet(isPresented: $reading) {
            // The sheet edits the same answers, so progress and edits survive opening and closing it.
            LongQuestionSheet(
                item: item, hostId: hostId, store: store, answers: shared, written: $written,
                onClearWritten: onClearWritten, step: shown)
        }
    }

    private var background: Color {
        placement == .docked ? Theme.Palette.card.mix(with: Theme.Palette.needsYou, by: 0.14) : Theme.Palette.card
    }

    private var dockedHeading: some View {
        HStack(spacing: 8) {
            StatusMark(mark: ThreadMark(status: .waiting, unread: false))
            Text("Waiting on you").font(.subheadline.weight(.semibold))
        }
    }

    /// Several questions: a stretch of a thin bar for each, the shown one in
    /// ink and the settled ones lighter, then which of how many it is. A
    /// stretch opens its question.
    private var progress: some View {
        HStack(spacing: 10) {
            HStack(spacing: 4) {
                ForEach(questions.indices, id: \.self) { index in
                    Button { step = index } label: {
                        Capsule()
                            .fill(
                                index == shown
                                    ? Theme.Palette.accent
                                    : Self.settled(current[questions[index].id]) ? Theme.Palette.accent.opacity(0.35) : Theme.Palette.quiet
                            )
                            .frame(height: 3)
                            .padding(.vertical, 6)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Question \(index + 1) of \(questions.count)")
                    .accessibilityAddTraits(index == shown ? .isSelected : [])
                }
            }
            Text("\(shown + 1) of \(questions.count)")
                .font(.caption.weight(.medium))
                .monospacedDigit()
                .foregroundStyle(Theme.Palette.muted)
        }
    }

    @ViewBuilder
    private var resolved: some View {
        if item.from != nil {
            Text("Answered by another thread on your behalf").font(.caption).foregroundStyle(.secondary)
        }
        if item.request?.dismissed == true {
            Text("Not answered").font(.caption).foregroundStyle(.secondary)
        }
        ForEach(questions) { question in
            MarkdownView(text: question.question)
            if let answer = question.answer {
                Text(answer.skipped == true ? "Skipped" : (answer.selected + [answer.text]).filter { !$0.isEmpty }.joined(separator: " · "))
                    .font(.footnote).foregroundStyle(.secondary)
            }
        }
    }

    /// Docked, the question scrolls inside the card when it is long, and in
    /// the sheet it fills the page; Skip and Answer stay in view below it.
    @ViewBuilder
    private func questionBody(_ question: Question) -> some View {
        switch placement {
        case .docked:
            ScrollView { pendingQuestion(question) }
                .scrollBounceBehavior(.basedOnSize)
                .frame(maxHeight: 280)
                .fixedSize(horizontal: false, vertical: true)
        case .sheet:
            ScrollView { pendingQuestion(question) }
                .scrollBounceBehavior(.basedOnSize)
        case .transcript:
            pendingQuestion(question)
        }
    }

    private func pendingQuestion(_ question: Question) -> some View {
        let answer = current[question.id] ?? Answer()
        let options = question.options ?? []
        // Docked with one question, the message box takes a written answer.
        let writes = placement != .docked || questions.count > 1
        return VStack(alignment: .leading, spacing: 10) {
            questionText(question.question, clipped: placement == .docked)
            if question.multiple == true, !options.isEmpty {
                Text("Choose any that apply").font(.caption).foregroundStyle(Theme.Palette.muted)
            }
            VStack(spacing: 0) {
                ForEach(Array(options.enumerated()), id: \.offset) { index, option in
                    if index > 0 { OptionDivider() }
                    OptionRow(text: option, selected: answer.selected.contains(option), multiple: question.multiple == true) {
                        choose(option, in: question, from: answer)
                    }
                    .accessibilityIdentifier("option-\(option)")
                }
                if writes {
                    if !options.isEmpty { OptionDivider() }
                    writeRow(question, answer: answer, alone: options.isEmpty)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func choose(_ option: String, in question: Question, from answer: Answer) {
        var next = answer
        if question.multiple == true {
            if next.selected.contains(option) { next.selected.removeAll { $0 == option } } else { next.selected.append(option) }
        } else {
            next.selected = next.selected == [option] ? [] : [option]
        }
        next.skipped = nil
        set(question.id, next)
    }

    /// The list's last row: "Write an answer", a field once tapped, or the
    /// field alone for a question without options.
    @ViewBuilder
    private func writeRow(_ question: Question, answer: Answer, alone: Bool) -> some View {
        let shared = boxAnswers
        if alone || typing.contains(question.id) || !(shared ? written : answer.text).isEmpty {
            HStack(alignment: .firstTextBaseline, spacing: 12) {
                Image(systemName: "pencil")
                    .font(.footnote.weight(.semibold))
                    .foregroundStyle(Theme.Palette.subtle)
                    .frame(width: 20)
                TextField(
                    alone ? "Your answer" : "Your own answer",
                    text: shared
                        ? Binding(get: { written }, set: { written = $0; set(question.id, Answer(selected: answer.selected)) })
                        : Binding(get: { answer.text }, set: { set(question.id, Answer(selected: answer.selected, text: $0)) }),
                    axis: .vertical
                )
                .lineLimit(1...5)
                .focused($writing, equals: question.id)
            }
            .padding(.vertical, 12)
            .accessibilityIdentifier("answer-text-\(question.id)")
        } else {
            Button {
                typing.insert(question.id)
                DispatchQueue.main.async { writing = question.id }
            } label: {
                HStack(spacing: 12) {
                    Image(systemName: "pencil").font(.footnote.weight(.semibold)).frame(width: 20)
                    Text("Write an answer")
                    Spacer(minLength: 0)
                }
                .foregroundStyle(Theme.Palette.muted)
                .frame(minHeight: 44)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
    }

    /// How much of a docked question shows before "Read the whole question",
    /// so the options stay above the message box.
    private let clip: CGFloat = 96

    /// The question; docked, its first lines, with the whole question a tap away.
    @ViewBuilder
    private func questionText(_ text: String, clipped: Bool) -> some View {
        if clipped {
            MarkdownView(text: text)
                .fixedSize(horizontal: false, vertical: true)
                .onGeometryChange(for: Bool.self) { $0.size.height > clip } action: { tall = $0 }
                .frame(maxHeight: clip, alignment: .top)
                .clipped()
                .overlay(alignment: .bottom) {
                    if tall {
                        LinearGradient(colors: [background.opacity(0), background], startPoint: .top, endPoint: .bottom)
                            .frame(height: 44)
                            .allowsHitTesting(false)
                    }
                }
            if tall {
                Button("Read the whole question") { reading = true }
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Theme.Palette.accent)
                    .accessibilityIdentifier("read-question")
            }
        } else {
            MarkdownView(text: text)
        }
    }

    /// Skip, then Next until the last question and Answer on it.
    private func actions(_ question: Question) -> some View {
        let last = shown == questions.count - 1
        let ready = last ? questions.allSatisfy { Self.settled(outgoing[$0.id]) } : Self.settled(outgoing[question.id])
        return HStack(spacing: 8) {
            Button("Skip") { skip(question) }
                .font(.subheadline.weight(.medium))
                .foregroundStyle(Theme.Palette.muted)
                .frame(minHeight: 44)
                .accessibilityIdentifier("skip")
            Spacer(minLength: 0)
            Button {
                if last { submit(outgoing) } else { step = shown + 1 }
            } label: {
                Text(sending ? "Sending…" : last ? "Answer" : "Next").frame(minWidth: 70)
            }
            .buttonStyle(InkButtonStyle())
            .disabled(sending || !ready)
            .accessibilityIdentifier(last ? "answer" : "next")
        }
    }

    /// Skips the shown question and opens the next one still open; with
    /// none left, sends the answers.
    private func skip(_ question: Question) {
        var answered = current
        answered[question.id] = Answer(skipped: true)
        set(question.id, Answer(skipped: true))
        if let open = questions.indices.first(where: { !Self.settled(answered[questions[$0].id]) }) {
            step = open
        } else {
            submit(answered)
        }
    }

    /// Sends `answers`. The box is cleared only when its text went with them
    /// and nothing was typed while they were on their way.
    private func submit(_ answers: [String: Answer]) {
        let text = written.trimmingCharacters(in: .whitespacesAndNewlines)
        let sentBox = boxAnswers && !text.isEmpty && questions.first.map { answers[$0.id]?.text == text } == true
        sending = true
        failed = false
        Task {
            do {
                try await store.answer(host: hostId, threadId: item.threadId, id: item.id, answers: answers)
                if sentBox {
                    writing = nil
                    if let onClearWritten {
                        onClearWritten(text)
                    } else if written.trimmingCharacters(in: .whitespacesAndNewlines) == text {
                        written = ""
                    }
                }
            } catch {
                store.error = "Answering a question failed: \(error.localizedDescription)"
                failed = true
                sending = false
            }
        }
    }
}

/// One option: a row of the question's list, 44 pt or taller. A circle for
/// one answer, a rounded square for several; a chosen one is filled with ink
/// and checked.
struct OptionRow: View {
    let text: String
    let selected: Bool
    let multiple: Bool
    let choose: () -> Void

    var body: some View {
        Button(action: choose) {
            HStack(alignment: .top, spacing: 12) {
                mark.frame(width: 20, height: 20)
                Text(text)
                    .multilineTextAlignment(.leading)
                    .foregroundStyle(.primary)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .padding(.vertical, 12)
            .frame(minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(text)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    @ViewBuilder
    private var mark: some View {
        let shape = multiple ? AnyShape(RoundedRectangle(cornerRadius: 5, style: .continuous)) : AnyShape(Circle())
        if selected {
            shape.fill(Theme.Palette.accent)
                .overlay(Image(systemName: "checkmark").font(.system(size: 10, weight: .bold)).foregroundStyle(Theme.Palette.page))
        } else {
            shape.stroke(Theme.Palette.subtle, lineWidth: 1.5)
        }
    }
}

/// The hairline between a question's rows, starting under their text.
private struct OptionDivider: View {
    var body: some View {
        Rectangle().fill(Theme.Palette.border).frame(height: 0.5).padding(.leading, 32)
    }
}

/// The one solid button on a card: ink, ivory in dark. Until it can be
/// pressed it is only a hairline outline.
struct InkButtonStyle: ButtonStyle {
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.subheadline.weight(.semibold))
            .foregroundStyle(enabled ? Theme.Palette.page : Theme.Palette.subtle)
            .padding(.horizontal, 20)
            .frame(minHeight: 44)
            .background(enabled ? Theme.Palette.accent.opacity(configuration.isPressed ? 0.8 : 1) : Color.clear, in: Capsule())
            .overlay {
                if !enabled { Capsule().stroke(Theme.Palette.border, lineWidth: 1) }
            }
    }
}

/// A second button beside the solid one: a hairline outline.
struct OutlineButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.subheadline.weight(.semibold))
            .foregroundStyle(.primary)
            .padding(.horizontal, 20)
            .frame(minHeight: 44)
            .background(configuration.isPressed ? Theme.Palette.surface : Color.clear, in: Capsule())
            .overlay(Capsule().stroke(Theme.Palette.border, lineWidth: 1))
    }
}

/// A long question whole: the question and its options scroll, and Skip and
/// Answer stay pinned at the foot, so they are never below the fold.
struct LongQuestionSheet: View {
    let item: Item
    let hostId: String
    let store: ThreadStore
    @Binding var answers: [String: Answer]
    @Binding var written: String
    var onClearWritten: ((String) -> Void)? = nil
    var step = 0
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            QuestionCard(
                item: item, hostId: hostId, store: store, placement: .sheet,
                answers: $answers, written: $written, onClearWritten: onClearWritten, step: step)
                .frame(maxHeight: .infinity, alignment: .top)
                .background(Theme.Palette.page)
                .navigationTitle("Question")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .topBarTrailing) {
                        Button { dismiss() } label: { Image(systemName: "xmark") }
                            .accessibilityLabel("Close")
                    }
                }
        }
        .onChange(of: item.state) { _, state in
            if state != .pending { dismiss() }
        }
    }
}

/// A pending approval: what it would run, in a mono block, with Deny and Allow.
struct ApprovalCard: View {
    let item: Item
    let hostId: String
    let store: ThreadStore
    var placement = RequestPlacement.transcript
    @State private var submission = ActionSubmission()
    @State private var response: Bool?

    private var feedback: ActionFeedback { submission.feedback }
    private var key: ThreadKey { ThreadKey(host: hostId, thread: item.threadId) }
    /// Allow only what shows in full: a request a cached row cut short waits for the transcript.
    private var wait: ApprovalWait? { ApprovalWait.of(item, transcript: store.transcript(key)) }
    /// Either answer needs the computer that asked: connected, with its current snapshot.
    private var live: Bool { store.hasCurrentSnapshot(hostId) }

    var body: some View {
        Group {
            if item.state != .pending {
                Text(item.text).font(.footnote).foregroundStyle(.secondary)
            } else {
                VStack(alignment: .leading, spacing: 12) {
                    if placement == .docked {
                        HStack(spacing: 8) {
                            StatusMark(mark: ThreadMark(status: .waiting, unread: false))
                            Text("Needs your approval").font(.subheadline.weight(.semibold))
                        }
                    } else {
                        Text("Needs your approval").font(.subheadline).foregroundStyle(Theme.Palette.muted)
                    }
                    // The computer it would run on, always: two computers can hold the same request.
                    Text("On \(store.host(hostId)?.name ?? hostId)")
                        .font(.footnote)
                        .foregroundStyle(Theme.Palette.muted)
                        .accessibilityIdentifier("approval-computer")
                    Text(item.text)
                        .font(Theme.Typeface.code)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(12)
                        .background(Theme.Palette.surface, in: Theme.shape(Theme.Radius.block))
                    if let wait {
                        VStack(alignment: .leading, spacing: 6) {
                            Text(Self.reason(wait)).font(.footnote).foregroundStyle(Theme.Palette.muted)
                            if wait != .partial {
                                Button("Try again") { store.ensureTranscript(key) }
                                    .font(.footnote.weight(.semibold))
                                    .accessibilityIdentifier("approval-load")
                            }
                        }
                        .accessibilityElement(children: .contain)
                        .accessibilityIdentifier("approval-wait")
                    }
                    if feedback != .ready, !feedback.help.isEmpty {
                        Text(feedback.help).font(.footnote).foregroundStyle(Theme.Palette.muted)
                    }
                    HStack(spacing: 10) {
                        Button { respond(false) } label: {
                            Text(response == false ? feedback.title("Deny", pending: "Sending…") : "Deny").frame(maxWidth: .infinity)
                        }
                        .buttonStyle(OutlineButtonStyle())
                        .accessibilityIdentifier("deny")
                        .disabled(!feedback.canSubmit || !live)
                        Button { respond(true) } label: {
                            Text(response == true ? feedback.title("Allow", pending: "Sending…") : "Allow").frame(maxWidth: .infinity)
                        }
                        .buttonStyle(InkButtonStyle())
                        .accessibilityIdentifier("approve")
                        .disabled(!ApprovalWait.allows(item, canSubmit: feedback.canSubmit && live, transcript: store.transcript(key)))
                    }
                }
                .padding(16)
                .background(
                    placement == .docked ? Theme.Palette.card.mix(with: Theme.Palette.needsYou, by: 0.14) : Theme.Palette.card,
                    in: Theme.shape(Theme.Radius.card)
                )
                .overlay(Theme.shape(Theme.Radius.card).stroke(Theme.Palette.border, lineWidth: 0.5))
            }
        }
        .onChange(of: item.state) { _, state in
            if state != .pending { submission.reconcile(effectConfirmed: true) }
        }
        .onChange(of: store.host(hostId)?.syncGeneration) { _, _ in
            submission.reconcile(effectConfirmed: item.state != .pending)
        }
    }

    static func reason(_ wait: ApprovalWait) -> String {
        switch wait {
        case .loading: "Loading the whole request. You can allow it once it shows in full; you can deny it now."
        case .failed: "Couldn’t load the whole request, so it can’t be allowed here yet. You can still deny it."
        case .partial: "Only the start of this request shows on this phone, so it can’t be allowed here. You can deny it, or allow it in River Pilot on the computer."
        }
    }

    private func respond(_ allow: Bool) {
        guard let request = submission.begin() else { return }
        response = allow
        Task {
            do {
                try await store.performAction(host: hostId, .approve(threadId: item.threadId, request: item.request?.id ?? item.id, allow: allow))
            } catch {
                if submission.fail(request, error: error) { store.resync(host: hostId) }
            }
        }
    }
}
