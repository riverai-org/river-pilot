import RiverPilotKit
import SwiftUI

/// The app's colours, type, radii and status marks. Views take these from
/// here and never name a system colour or a literal radius themselves.
///
/// Colours live in `Assets.xcassets/Theme`, each with a light and a dark
/// value: the desktop's River Pilot theme (`src/style.css`), warm graphite and ink,
/// under its token names so the two apps and Android can share one table.
/// Colour means state and nothing else: amber needs you, red stopped or
/// failed, green passed, blue unread. Buttons and links are ink.
enum Theme {
    enum Palette {
        /// The ground every page sits on.
        static let page = Color(.Theme.page)
        /// What the user acts on: question, approval and project cards.
        static let card = Color(.Theme.card)
        /// A block set into a card or the page: options, code, strips.
        static let surface = Color(.Theme.surface)
        /// A block set into a surface: code inside a card, a pressed control.
        static let inset = Color(.Theme.inset)
        /// Hairlines between rows and around cards.
        static let border = Color(.Theme.border)
        static let muted = Color(.Theme.muted)
        static let subtle = Color(.Theme.subtle)
        /// The ink: buttons, links, Send. `AccentColor` in the asset catalog,
        /// named so a toolbar's vibrancy or a tint cannot restyle it.
        static let accent = Color("AccentColor")
        static let unread = Color(.Theme.unread)
        /// The one amber for whatever waits on the user, the same in light and dark.
        static let needsYou = Color(.Theme.needsYou)
        /// Figures and text drawn on `needsYou`.
        static let needsYouInk = Color(.Theme.needsYouInk)
        static let error = Color(.Theme.error)
        static let warning = Color(.Theme.warning)
        static let success = Color(.Theme.success)
        /// The bar's quiet threads.
        static let quiet = Color(.Theme.quiet)
        /// The user's own message.
        static let userBubble = Color(.Theme.bubble)
        /// Behind a request docked above the message box.
        static let needsYouWash = needsYou.opacity(0.16)

        /// A project's colour, by the index the host gives it: the desktop's
        /// `--warp-N` hues at a calm chroma, so a tinted card stays readable.
        static func warp(_ index: Int) -> Color {
            let hues: [Double] = [250, 155, 65, 305, 20, 200, 350, 110, 300, 280, 325, 350, 27, 10]
            let hue = hues[abs(index) % hues.count] / 360
            return Color(hue: hue, saturation: 0.42, brightness: 0.62)
        }

        /// A project card's ground: the card tinted with its project's colour.
        static func tint(_ index: Int?) -> Color {
            guard let index else { return card }
            return card.mix(with: warp(index), by: 0.1)
        }
    }

    enum Radius {
        /// Code and tool output.
        static let block: CGFloat = 10
        /// Options and strips set into a card.
        static let control: CGFloat = 12
        /// Message bubbles.
        static let bubble: CGFloat = 20
        /// Question, approval and project cards.
        static let card: CGFloat = 22
    }

    /// Text styles, all Dynamic Type.
    enum Typeface {
        /// A root page's headline: San Francisco semibold.
        static let headline = Font.title.weight(.semibold)
        /// A page's name above its headline, and a section's.
        static let label = Font.caption.weight(.semibold)
        /// Text in cards, sheets and controls, and every text that sets no
        /// font: a step under the system's body.
        static let body = Font.subheadline
        /// A transcript's messages, a step up from `body` for reading.
        static let reading = Font.callout
        static let rowTitle = Font.callout
        static let rowTitleUnread = Font.callout.weight(.semibold)
        static let detail = Font.footnote
        static let code = Font.system(.footnote, design: .monospaced)
        static let codeSmall = Font.system(.caption, design: .monospaced)
        static let codeTiny = Font.system(.caption2, design: .monospaced)
    }

    enum Metrics {
        /// Side margins of every page.
        static let margin: CGFloat = 20
        /// What a root page leaves clear at its foot for the tab bar.
        static let dockClearance: CGFloat = 96
        /// The Mac's mark and the round buttons at a root page's top: one size, smaller than the bar's own.
        static let barButton: CGFloat = 34
    }

    static func shape(_ radius: CGFloat) -> RoundedRectangle {
        RoundedRectangle(cornerRadius: radius, style: .continuous)
    }

    /// `fadesTowardFoot`'s mask: a smoothstep from whole to 2% over the first
    /// three quarters, so no kink shows as a band, and never quite gone.
    static let footFade: [Gradient.Stop] = (0...16).map { step in
        let at = Double(step) / 16
        let t = min(1, at / 0.75)
        return Gradient.Stop(color: .black.opacity(1 - 0.98 * t * t * (3 - 2 * t)), location: at)
    }

    /// A time as short as a row has room for: "now", "4m", "9:12" today,
    /// "Tue" this week, then the date.
    static func shortTime(_ date: Date, now: Date = Date()) -> String {
        let seconds = now.timeIntervalSince(date)
        if seconds < 60 { return "now" }
        if seconds < 60 * 60 { return "\(Int(seconds / 60))m" }
        let calendar = Calendar.current
        if calendar.isDate(date, inSameDayAs: now) { return date.formatted(date: .omitted, time: .shortened) }
        if seconds < 6 * 24 * 60 * 60 { return date.formatted(.dateTime.weekday(.abbreviated)) }
        return date.formatted(.dateTime.month(.abbreviated).day())
    }
}

extension View {
    /// What scrolls under floating chrome fades out toward the screen's foot,
    /// so the chrome floats over the page with no bar of its own: one smooth
    /// ease from whole to a trace over the last `height` points, reached a
    /// little before the edge.
    func fadesTowardFoot(height: CGFloat = 130) -> some View {
        mask {
            VStack(spacing: 0) {
                Color.black
                LinearGradient(stops: Theme.footFade, startPoint: .top, endPoint: .bottom).frame(height: height)
            }
            .ignoresSafeArea()
        }
    }

    /// The floating chrome's material: Liquid Glass on iOS 26 and later, a
    /// thick material with a hairline before it.
    @ViewBuilder
    func riverPilotGlass<S: Shape>(_ shape: S, interactive: Bool = false) -> some View {
        if #available(iOS 26, *) {
            glassEffect(interactive ? .regular.interactive() : .regular, in: shape)
        } else {
            background(.regularMaterial, in: shape)
                .overlay(shape.stroke(Theme.Palette.border, lineWidth: 0.5))
                .shadow(color: .black.opacity(0.1), radius: 14, y: 5)
        }
    }

    /// A card: what the user acts on.
    func riverPilotCard(_ fill: Color = Theme.Palette.card) -> some View {
        background(fill, in: Theme.shape(Theme.Radius.card))
            .overlay(Theme.shape(Theme.Radius.card).stroke(Theme.Palette.border, lineWidth: 0.5))
    }
}

extension ThreadMark.Tone {
    var color: Color {
        switch self {
        case .text: .primary
        case .unread: Theme.Palette.unread
        case .needsYou: Theme.Palette.needsYou
        case .error: Theme.Palette.error
        case .muted: Theme.Palette.muted
        case .subtle: Theme.Palette.subtle
        }
    }
}

extension FleetState {
    /// The colour of this state's stretch of the header's bar.
    var color: Color {
        switch self {
        case .needsYou: Theme.Palette.needsYou
        case .stopped: Theme.Palette.error
        case .working: Theme.Palette.accent
        case .finished: Theme.Palette.unread
        case .quiet: Theme.Palette.quiet
        }
    }

    /// The state in a few words, for the bar's key and VoiceOver.
    func phrase(_ count: Int) -> String {
        switch self {
        case .needsYou: count == 1 ? "1 needs you" : "\(count) need you"
        case .stopped: "\(count) stopped"
        case .working: "\(count) working"
        case .finished: "\(count) finished"
        case .quiet: "\(count) quiet"
        }
    }
}

/// A thread's state as one of the desktop's six shapes, drawn on its 16-unit
/// grid and scaled with the text beside it. Decorative: the row says the
/// state in words to VoiceOver.
struct StatusMark: View {
    let mark: ThreadMark
    @ScaledMetric(relativeTo: .body) private var unit: CGFloat = 1

    var body: some View {
        ZStack {
            switch mark.shape {
            case .arc:
                Circle().trim(from: 0, to: 0.75)
                    .stroke(style: StrokeStyle(lineWidth: 2 * unit, lineCap: .round))
                    .rotationEffect(.degrees(-45))
                    .frame(width: 10 * unit, height: 10 * unit)
            case .diamond:
                RoundedRectangle(cornerRadius: unit)
                    .frame(width: 7.5 * unit, height: 7.5 * unit)
                    .rotationEffect(.degrees(45))
            case .dashedRing:
                Circle()
                    .stroke(style: StrokeStyle(lineWidth: 1.5 * unit, dash: [2.67 * unit, 1.78 * unit]))
                    .frame(width: 8.5 * unit, height: 8.5 * unit)
            case .dot:
                Circle().frame(width: 10 * unit, height: 10 * unit)
            case .ring:
                Circle().stroke(lineWidth: 1.5 * unit).frame(width: 8.5 * unit, height: 8.5 * unit)
            case .square:
                RoundedRectangle(cornerRadius: 2 * unit).frame(width: 10 * unit, height: 10 * unit)
            }
        }
        .foregroundStyle(mark.tone.color)
        .frame(width: 16 * unit, height: 16 * unit)
        .overlay(alignment: mark.unreadCentre ? .center : .topTrailing) {
            if mark.unreadBadge || mark.unreadCentre {
                Circle().fill(Theme.Palette.unread)
                    .frame(width: (mark.unreadCentre ? 6 : 5) * unit, height: (mark.unreadCentre ? 6 : 5) * unit)
            }
        }
        .accessibilityHidden(true)
    }
}

/// The app's mark, a chevron over a wave, as in its icon.
struct BrandMark: View {
    var body: some View {
        Canvas { context, size in
            let unit = min(size.width, size.height) / 24
            var chevron = Path()
            chevron.move(to: CGPoint(x: 4.6 * unit, y: 13 * unit))
            chevron.addLine(to: CGPoint(x: 12 * unit, y: 7 * unit))
            chevron.addLine(to: CGPoint(x: 19.4 * unit, y: 13 * unit))
            var wave = Path()
            wave.move(to: CGPoint(x: 5.2 * unit, y: 18.5 * unit))
            wave.addCurve(
                to: CGPoint(x: 11.4 * unit, y: 18 * unit), control1: CGPoint(x: 7.1 * unit, y: 17.3 * unit),
                control2: CGPoint(x: 9.2 * unit, y: 17 * unit))
            wave.addCurve(
                to: CGPoint(x: 18.8 * unit, y: 17.6 * unit), control1: CGPoint(x: 13.7 * unit, y: 19 * unit),
                control2: CGPoint(x: 16 * unit, y: 19.2 * unit))
            context.stroke(chevron, with: .foreground, style: StrokeStyle(lineWidth: 2.7 * unit))
            context.stroke(wave, with: .foreground, style: StrokeStyle(lineWidth: 2.5 * unit))
        }
        .accessibilityHidden(true)
    }
}

/// A row of pills that wraps to the next line when it runs out of room.
struct FlowLayout: Layout {
    var spacing: CGFloat = 6
    var lineSpacing: CGFloat = 6

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? .infinity
        var x: CGFloat = 0
        var y: CGFloat = 0
        var line: CGFloat = 0
        var widest: CGFloat = 0
        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if x > 0, x + size.width > width {
                y += line + lineSpacing
                x = 0
                line = 0
            }
            x += size.width + spacing
            line = max(line, size.height)
            widest = max(widest, x - spacing)
        }
        return CGSize(width: min(widest, width), height: y + line)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var x = bounds.minX
        var y = bounds.minY
        var line: CGFloat = 0
        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if x > bounds.minX, x + size.width > bounds.maxX {
                y += line + lineSpacing
                x = bounds.minX
                line = 0
            }
            subview.place(at: CGPoint(x: x, y: y), proposal: ProposedViewSize(size))
            x += size.width + spacing
            line = max(line, size.height)
        }
    }
}

/// A pill: one fact about a pull request.
struct Pill: View {
    let badge: PullRequestBadge

    var body: some View {
        HStack(spacing: 4) {
            switch badge.tone {
            case .good: Image(systemName: "checkmark").font(.caption2.weight(.bold))
            case .bad: Image(systemName: "xmark").font(.caption2.weight(.bold))
            case .running: StatusMark(mark: ThreadMark(status: .running, unread: false)).scaleEffect(0.75).frame(width: 12, height: 12)
            case .plain: EmptyView()
            }
            Text(badge.text)
        }
        .font(.caption.weight(.semibold))
        .padding(.horizontal, 9)
        .frame(height: 23)
        .foregroundStyle(foreground)
        .background(background, in: Capsule())
    }

    private var foreground: Color {
        switch badge.tone {
        case .good: Theme.Palette.success
        case .bad: Theme.Palette.error
        case .running, .plain: Theme.Palette.muted
        }
    }

    private var background: Color {
        switch badge.tone {
        case .good: Theme.Palette.success.opacity(0.13)
        case .bad: Theme.Palette.error.opacity(0.11)
        case .running, .plain: Theme.Palette.surface
        }
    }
}
