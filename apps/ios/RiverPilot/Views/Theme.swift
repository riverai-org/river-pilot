import RiverPilotKit
import SwiftUI
import UIKit

/// The app's colours, type, radii and status marks. Views take these from
/// here and never name a system colour or a literal radius themselves.
///
/// Colours live in `Assets.xcassets/Theme`, each with a light and a dark
/// value: cool greys and ink, after the native app's `PilotTheme`.
/// Colour means state or a warp and nothing else: amber needs you, red stopped
/// or failed, green passed, blue unread. Buttons and links are ink.
enum Theme {
    enum Palette {
        /// The ground every page sits on, but a conversation.
        static let page = Theme.themed(.page, UIColor(resource: .Theme.page))
        /// A conversation's ground.
        static let canvas = Theme.themed(.canvas, UIColor(resource: .Theme.canvas))
        /// What floats over a conversation or groups work in it: the message box, a run of work.
        static let panel = Theme.themed(.panel, UIColor(resource: .Theme.panel))
        /// What the user acts on: question, approval and project cards.
        static let card = Theme.themed(.card, UIColor(resource: .Theme.card))
        /// A block set into a card or the page: options, code, strips.
        static let surface = Theme.themed(.surface, UIColor(resource: .Theme.surface))
        /// A block set into a surface: code inside a card, a pressed control.
        static let inset = Theme.themed(.inset, UIColor(resource: .Theme.inset))
        /// Under a finger.
        static let pressed = Theme.themed(.pressed, UIColor(resource: .Theme.pressed))
        /// Behind inline code.
        static let code = Theme.themed(.code, UIColor(resource: .Theme.code))
        /// Hairlines between rows and around cards.
        static let border = Theme.themed(.border, UIColor(resource: .Theme.border))
        /// The outline of a button with no fill, which has to be seen on its own.
        static let controlBorder = Theme.themed(.controlBorder, UIColor(resource: .Theme.controlBorder))
        static let muted = Theme.themed(.muted, UIColor(resource: .Theme.muted))
        static let subtle = Theme.themed(.subtle, UIColor(resource: .Theme.subtle))
        /// The ink: buttons, links, Send. `AccentColor` in the asset catalog,
        /// named so a toolbar's vibrancy or a tint cannot restyle it.
        static let accent = Theme.themed(.accent, UIColor(named: "AccentColor") ?? .label)
        static let unread = Theme.themed(.unread, UIColor(resource: .Theme.unread))
        /// The one amber for whatever waits on the user, the same in light and dark.
        static let needsYou = Color(.Theme.needsYou)
        /// The same amber as a small mark or text, dark enough to read on a light page.
        static let needsYouMark = Color(.Theme.needsYouMark)
        /// Figures and text drawn on `needsYou`.
        static let needsYouInk = Color(.Theme.needsYouInk)
        static let error = Theme.themed(.error, UIColor(resource: .Theme.error))
        static let warning = Theme.themed(.warning, UIColor(resource: .Theme.warning))
        static let success = Theme.themed(.success, UIColor(resource: .Theme.success))
        /// The bar's quiet threads.
        static let quiet = Theme.themed(.quiet, UIColor(resource: .Theme.quiet))
        /// The user's own message.
        static let userBubble = Theme.themed(.bubble, UIColor(resource: .Theme.bubble))

        /// The desktop's `--warp-N` colours (OKLCH) as sRGB, light and dark.
        private nonisolated static let warps: [(light: UInt32, dark: UInt32)] = [
            (0x4675A4, 0x8AB5E3), (0x42815A, 0x88C19B), (0x966634, 0xD5A77B), (0x7E649C, 0xBDA5DA), (0x9F5B5C, 0xE09D9C),
            (0x118186, 0x6FC1C5), (0x995B79, 0xD99CB8), (0x757633, 0xB4B67A), (0x7233BB, 0xB88DFF), (0x5449D0, 0x979CFF),
            (0x9827A0, 0xDF7BE5), (0xB8217C, 0xF780BC), (0xBE1219, 0xFF7266), (0xA90042, 0xF55A7D),
        ]
        /// Desktop Clearwater OKLab mix shares (`apps/desktop/src/themes.css`).
        nonisolated static let clearwaterFillShare = 0.09
        nonisolated static let clearwaterInkShare = 0.55
        nonisolated static let clearwaterInkMutedShare = 0.85
        nonisolated static var warpCount: Int { warps.count }

        private static let pageUI = Theme.themedUI(.page, UIColor(resource: .Theme.page))
        private static let cardUI = Theme.themedUI(.card, UIColor(resource: .Theme.card))
        private static let borderUI = Theme.themedUI(.border, UIColor(resource: .Theme.border))
        private static let mutedUI = Theme.themedUI(.muted, UIColor(resource: .Theme.muted))
        private static let warpColors: [Color] = warps.map { pair in
            Color(uiColor: UIColor { traits in
                let hex = traits.userInterfaceStyle == .dark ? pair.dark : pair.light
                return Theme.srgbUIColor(hex)
            })
        }
        private static let warpInkColors: [Color] = warps.map { pair in
            Color(uiColor: UIColor { traits in
                let hex = traits.userInterfaceStyle == .dark ? pair.dark : pair.light
                let warp = Theme.srgbUIColor(hex)
                if traits.palette == .clearwater {
                    return Theme.mixOKLab(warp, share: clearwaterInkShare, with: Theme.threadInkUI.resolvedColor(with: traits))
                }
                return warp
            })
        }
        private static let warpInkMutedColors: [Color] = warps.map { pair in
            Color(uiColor: UIColor { traits in
                if traits.palette == .clearwater {
                    let hex = traits.userInterfaceStyle == .dark ? pair.dark : pair.light
                    let warp = Theme.srgbUIColor(hex)
                    let base = cardUI.resolvedColor(with: traits)
                    let fill = Theme.mixOKLab(warp, share: clearwaterFillShare, with: base)
                    let ink = Theme.mixOKLab(warp, share: clearwaterInkShare, with: Theme.threadInkUI.resolvedColor(with: traits))
                    return Theme.mixOKLab(ink, share: clearwaterInkMutedShare, with: fill)
                }
                return mutedUI.resolvedColor(with: traits)
            })
        }
        private static let warpFillColors: [Color] = warps.map { pair in
            Color(uiColor: UIColor { traits in
                let base = cardUI.resolvedColor(with: traits)
                let hex = traits.userInterfaceStyle == .dark ? pair.dark : pair.light
                if traits.palette == .clearwater {
                    return Theme.mixOKLab(Theme.srgbUIColor(hex), share: clearwaterFillShare, with: base)
                }
                var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 1
                base.getRed(&r, green: &g, blue: &b, alpha: &a)
                let wr = CGFloat(hex >> 16 & 0xFF) / 255
                let wg = CGFloat(hex >> 8 & 0xFF) / 255
                let wb = CGFloat(hex & 0xFF) / 255
                return UIColor(
                    red: r * 0.94 + wr * 0.06,
                    green: g * 0.94 + wg * 0.06,
                    blue: b * 0.94 + wb * 0.06,
                    alpha: a)
            })
        }
        private static let warpEdgeColors: [Color] = warps.map { pair in
            Color(uiColor: UIColor { traits in
                // Desktop Clearwater renders warps as a borderless wash (`border-color: transparent`).
                if traits.palette == .clearwater { return .clear }
                let hex = traits.userInterfaceStyle == .dark ? pair.dark : pair.light
                return UIColor(
                    red: CGFloat(hex >> 16 & 0xFF) / 255,
                    green: CGFloat(hex >> 8 & 0xFF) / 255,
                    blue: CGFloat(hex & 0xFF) / 255,
                    alpha: 0.26)
            })
        }
        private static let warpPlainFill = Color(uiColor: UIColor { traits in
            if traits.palette == .clearwater { return pageUI.resolvedColor(with: traits) }
            return cardUI.resolvedColor(with: traits)
        })
        private static let warpPlainEdge = Color(uiColor: UIColor { traits in
            if traits.palette == .clearwater { return .clear }
            return borderUI.resolvedColor(with: traits)
        })

        /// A warp's colour, by the index the host gives it.
        static func warp(_ index: Int) -> Color { warpColors[abs(index % warpColors.count)] }
        /// A warp's header/tag ink: in Clearwater, mixed with text in OKLab to match desktop contrast.
        static func warpInk(_ index: Int) -> Color { warpInkColors[abs(index % warpInkColors.count)] }
        /// Secondary controls on a warp header (`+`): tinted muted ink in Clearwater, standard muted otherwise.
        static func warpInkMuted(_ index: Int) -> Color { warpInkMutedColors[abs(index % warpInkMutedColors.count)] }

        /// A warp card's ground: in Clearwater, a 9% OKLab wash over the card ground (page when unwarped); otherwise the card with a 6% tint.
        static func warpFill(_ index: Int?) -> Color { index.map { warpFillColors[abs($0 % warpFillColors.count)] } ?? warpPlainFill }
        /// The outline of that card: transparent in Clearwater to match desktop, tinted hairline otherwise.
        static func warpEdge(_ index: Int?) -> Color { index.map { warpEdgeColors[abs($0 % warpEdgeColors.count)] } ?? warpPlainEdge }
    }

    nonisolated static func srgbUIColor(_ hex: UInt32) -> UIColor {
        UIColor(
            red: CGFloat(hex >> 16 & 0xFF) / 255,
            green: CGFloat(hex >> 8 & 0xFF) / 255,
            blue: CGFloat(hex & 0xFF) / 255,
            alpha: 1)
    }

    /// `color-mix(in oklab, a share, b)` using Björn Ottosson's sRGB ↔ OKLab matrices,
    /// matching `apps/desktop/src/themes.css` and `tests/clearwater-warps.test.ts`.
    nonisolated static func mixOKLab(_ a: UIColor, share: Double, with b: UIColor) -> UIColor {
        let (ar, ag, ab, aa) = srgbComponents(a)
        let (br, bg, bb, ba) = srgbComponents(b)
        let la = srgbToOKLab(ar, ag, ab)
        let lb = srgbToOKLab(br, bg, bb)
        let rest = 1 - share
        let (r, g, bl) = oklabToSRGB(
            la.0 * share + lb.0 * rest,
            la.1 * share + lb.1 * rest,
            la.2 * share + lb.2 * rest)
        return UIColor(red: r, green: g, blue: bl, alpha: aa * share + ba * rest)
    }

    private nonisolated static func srgbComponents(_ color: UIColor) -> (Double, Double, Double, Double) {
        var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 1
        if color.getRed(&r, green: &g, blue: &b, alpha: &a) {
            return (Double(r), Double(g), Double(b), Double(a))
        }
        if let space = CGColorSpace(name: CGColorSpace.sRGB),
           let converted = color.cgColor.converted(to: space, intent: .defaultIntent, options: nil),
           let components = converted.components, components.count >= 3
        {
            let alpha = components.count >= 4 ? components[3] : converted.alpha
            return (Double(components[0]), Double(components[1]), Double(components[2]), Double(alpha))
        }
        return (0, 0, 0, Double(color.cgColor.alpha))
    }

    private nonisolated static func srgbToLinear(_ channel: Double) -> Double {
        let magnitude = abs(channel)
        return magnitude <= 0.04045 ? channel / 12.92 : copysign(pow((magnitude + 0.055) / 1.055, 2.4), channel)
    }

    private nonisolated static func linearToSRGB(_ channel: Double) -> Double {
        channel <= 0.0031308 ? 12.92 * channel : 1.055 * pow(max(channel, 0), 1 / 2.4) - 0.055
    }

    private nonisolated static func srgbToOKLab(_ r: Double, _ g: Double, _ b: Double) -> (Double, Double, Double) {
        let lr = srgbToLinear(r), lg = srgbToLinear(g), lb = srgbToLinear(b)
        let l = cbrt(0.4122214708 * lr + 0.5363325363 * lg + 0.0514459929 * lb)
        let m = cbrt(0.2119034982 * lr + 0.6806995451 * lg + 0.1073969566 * lb)
        let s = cbrt(0.0883024619 * lr + 0.2817188376 * lg + 0.6299787005 * lb)
        return (
            0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
            1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
            0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s
        )
    }

    private nonisolated static func oklabToSRGB(_ lightness: Double, _ a: Double, _ b: Double) -> (Double, Double, Double) {
        let l = pow(lightness + 0.3963377774 * a + 0.2158037573 * b, 3)
        let m = pow(lightness - 0.1055613458 * a - 0.0638541728 * b, 3)
        let s = pow(lightness - 0.0894841775 * a - 1.291485548 * b, 3)
        return (
            min(1, max(0, linearToSRGB(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s))),
            min(1, max(0, linearToSRGB(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s))),
            min(1, max(0, linearToSRGB(-0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s)))
        )
    }

    /// River Pilot's launch colours, behind the welcome and pairing pages in light
    /// and dark alike: the ground and marks of the
    /// hosted sign-in preset's launch card.
    enum Launch {
        static let ground = [
            Color(red: 0x0A / 255, green: 0x14 / 255, blue: 0x33 / 255),
            Color(red: 0x18 / 255, green: 0x35 / 255, blue: 0x84 / 255),
            Color(red: 0x1F / 255, green: 0x41 / 255, blue: 0x96 / 255),
        ]
        static let mark = Color(red: 0xF0 / 255, green: 0xF4 / 255, blue: 1)
        static let ink = Color.white
        static let muted = Color(red: 0xDF / 255, green: 0xE7 / 255, blue: 1).opacity(0.82)
        /// The headline's own shading, top to bottom.
        static let headline = LinearGradient(colors: [.white, mark, Color(red: 0xCF / 255, green: 0xDC / 255, blue: 1)], startPoint: .top, endPoint: .bottom)
    }

    enum Radius {
        /// Code and tool output.
        static let block: CGFloat = 10
        /// Options and strips set into a card.
        static let control: CGFloat = 12
        /// Message bubbles.
        static let bubble: CGFloat = 12
        /// Question, approval and project cards.
        static let card: CGFloat = 16
        /// A warp's card in the thread list, and the bar above it.
        nonisolated static let warp: CGFloat = 14
        /// The message box.
        static let composer: CGFloat = 22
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
        /// A transcript's messages.
        static let reading = Font.subheadline
        /// A thread in the list, one line of it, and what sits at its end.
        static let threadRow = Font.callout
        static let threadRowUnread = Font.callout.weight(.semibold)
        static let threadAge = Font.footnote.monospacedDigit()
        static let badge = Font.caption.weight(.semibold).monospacedDigit()
        /// A warp's name over its threads.
        static let warpName = Font.callout.weight(.semibold)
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
        /// Between a transcript's entries, and what a message of the user's adds above it,
        /// so each question stands with its answer.
        static let entryGap: CGFloat = 12
        static let turnGap: CGFloat = 10
        /// Side margins of a conversation, and of the thread list.
        static let reading: CGFloat = 16
        static let list: CGFloat = 14
        /// What a root page leaves clear at its foot for the tab bar.
        static let dockClearance: CGFloat = 96
        /// The floating dock including its bottom padding.
        static let dockHeight: CGFloat = 58
        /// The Mac's mark and the round buttons at a root page's top: one size, smaller than the bar's own.
        static let barButton: CGFloat = 44
    }

    /// A message of the user's: its last corner points at the edge it was sent from.
    static let bubble = UnevenRoundedRectangle(
        topLeadingRadius: Radius.bubble, bottomLeadingRadius: Radius.bubble, bottomTrailingRadius: 3, topTrailingRadius: Radius.bubble, style: .continuous)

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

    /// Matching smoothstep stops for an overlay into `ground`, avoiding a full-screen offscreen `.mask` pass.
    static func footOverlayStops(into ground: Color) -> [Gradient.Stop] {
        (0...8).map { step in
            let at = Double(step) / 8
            let t = min(1, at / 0.75)
            return Gradient.Stop(color: ground.opacity(0.98 * t * t * (3 - 2 * t)), location: at)
        }
    }

    /// How long ago, in one step: "now", "4m", "3h", "2d", then the date.
    static func age(_ date: Date, now: Date = Date()) -> String {
        let seconds = now.timeIntervalSince(date)
        if seconds < 60 { return "now" }
        if seconds < 60 * 60 { return "\(Int(seconds / 60))m" }
        if seconds < 24 * 60 * 60 { return "\(Int(seconds / 3600))h" }
        if seconds < 30 * 24 * 60 * 60 { return "\(Int(seconds / 86400))d" }
        return date.formatted(.dateTime.month(.abbreviated).day())
    }

    /// Relative elapsed phrase for output messages: `"just now"`, `"4m ago"`, `"1h ago"`, `"3d ago"`.
    static func relativeAge(_ date: Date, now: Date = Date()) -> String {
        let seconds = max(0, now.timeIntervalSince(date))
        if seconds < 60 { return "just now" }
        if seconds < 60 * 60 { return "\(Int(seconds / 60))m ago" }
        if seconds < 24 * 60 * 60 { return "\(Int(seconds / 3600))h ago" }
        if seconds < 30 * 24 * 60 * 60 { return "\(Int(seconds / 86400))d ago" }
        return date.formatted(.dateTime.month(.abbreviated).day())
    }

    /// When a message was sent: the time today, else with its day.
    static func sentTime(_ date: Date) -> String {
        Calendar.current.isDateInToday(date)
            ? date.formatted(date: .omitted, time: .shortened)
            : date.formatted(.dateTime.month(.abbreviated).day().hour().minute())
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
    @ViewBuilder
    func fadesTowardFoot(height: CGFloat = 130, into ground: Color = Theme.Palette.page) -> some View {
        if height > 0 {
            overlay(alignment: .bottom) {
                LinearGradient(stops: Theme.footOverlayStops(into: ground), startPoint: .top, endPoint: .bottom)
                    .frame(height: height)
                    .ignoresSafeArea(edges: .bottom)
                    .allowsHitTesting(false)
                    .accessibilityHidden(true)
            }
        } else {
            self
        }
    }

    /// As `fadesTowardFoot`, and shielding the top bar with `ground` plus a compact `14 pt`
    /// soft fade right at the bar's lower edge (`bar + 6 pt` total) so chat text never overlaps
    /// header text without leaving a tall dark band below the bar.
    func fadesTowardHeadAndFoot(foot: CGFloat = 130, into ground: Color = Theme.Palette.canvas) -> some View {
        let stops = Theme.footOverlayStops(into: ground)
        return overlay(alignment: .top) {
            GeometryReader { geometry in
                let bar = geometry.safeAreaInsets.top
                let solidHeight = max(0, bar - 8)
                let fadeHeight: CGFloat = bar > 0 ? 14 : 0
                VStack(spacing: 0) {
                    if solidHeight > 0 {
                        ground.frame(height: solidHeight)
                    }
                    if fadeHeight > 0 {
                        LinearGradient(stops: stops, startPoint: .bottom, endPoint: .top)
                            .frame(height: fadeHeight)
                    }
                }
                .ignoresSafeArea(edges: .top)
            }
            .allowsHitTesting(false)
            .accessibilityHidden(true)
        }
        .overlay(alignment: .bottom) {
            if foot > 0 {
                LinearGradient(stops: stops, startPoint: .top, endPoint: .bottom)
                    .frame(height: foot)
                    .ignoresSafeArea(edges: .bottom)
                    .allowsHitTesting(false)
                    .accessibilityHidden(true)
            }
        }
    }

    /// Turns off the system's own effect where a scroll view's content passes under the top bar, on
    /// iOS 26 and later, for a view that draws its own.
    @ViewBuilder
    func noSystemTopScrollEdge() -> some View {
        if #available(iOS 26, *) { scrollEdgeEffectHidden(true, for: .top) } else { self }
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
        case .text: Theme.threadInk
        case .unread: Theme.Palette.unread
        case .needsYou: Theme.threadWarning
        case .error: Theme.Palette.error
        case .muted: Theme.threadMuted
        case .subtle: Theme.threadSubtle
        }
    }

    var uiColor: UIColor {
        switch self {
        case .text: Theme.threadInkUI
        case .unread: Theme.themedUI(.unread, UIColor(resource: .Theme.unread))
        case .needsYou: Theme.threadWarningUI
        case .error: Theme.themedUI(.error, UIColor(resource: .Theme.error))
        case .muted: Theme.threadMutedUI
        case .subtle: Theme.threadSubtleUI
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
    /// Only the sidebar and open thread animate the working arc.
    var spins = false
    var inHeader = false
    @ScaledMetric(relativeTo: .body) private var unit: CGFloat = 1

    var body: some View {
        ZStack {
            switch mark.shape {
            case .arc:
                WorkingArc(unit: unit, spins: spins, tone: mark.tone)
            case .diamond:
                Rectangle().fill().stroke(.foreground, style: StrokeStyle(lineWidth: unit, lineJoin: .round))
                    .frame(width: 7.071 * unit, height: 7.071 * unit)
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
        .foregroundStyle(inHeader && mark.tone == .needsYou ? Theme.Palette.warning : mark.tone.color)
        .frame(width: 16 * unit, height: 16 * unit)
        .overlay(alignment: mark.unreadCentre ? .center : .topTrailing) {
            if mark.unreadBadge || mark.unreadCentre {
                Circle().fill(Theme.Palette.unread)
                    .frame(width: (mark.unreadCentre ? 6 : 5) * unit, height: (mark.unreadCentre ? 6 : 5) * unit)
                    .overlay(Circle().stroke(Theme.Palette.card, lineWidth: mark.unreadCentre ? 0 : 1.5 * unit))
                    .offset(x: mark.unreadCentre ? 0 : -0.5 * unit, y: mark.unreadCentre ? 0 : 0.5 * unit)
            }
        }
        .accessibilityHidden(true)
    }
}

/// The working mark's arc. While it turns, Core Animation turns it outside the
/// app's own process, so a list full of working threads asks nothing of
/// SwiftUI or the main thread frame by frame, and scrolls as an idle one does.
/// Every arc keeps one clock, so they turn together, also through a list that
/// reuses its rows. It is still in the background and with Reduce Motion.
private struct WorkingArc: View {
    let unit: CGFloat
    let spins: Bool
    let tone: ThreadMark.Tone
    @Environment(\.accessibilityReduceMotion) private var still
    @Environment(\.scenePhase) private var phase

    var body: some View {
        if spins && !still {
            SpinningArc(side: 10 * unit, lineWidth: 2 * unit, uiColour: tone.uiColor, turning: phase == .active)
                .frame(width: 10 * unit, height: 10 * unit)
        } else {
            Circle().trim(from: 0, to: 0.75)
                .stroke(style: StrokeStyle(lineWidth: 2 * unit, lineCap: .round))
                .frame(width: 10 * unit, height: 10 * unit)
                .rotationEffect(.degrees(-45))
        }
    }
}

/// The turning arc: one shape layer, drawn once, under a rotation that runs
/// on the render server without subscribing to `@Environment(\.self)`.
private struct SpinningArc: UIViewRepresentable {
    let side: CGFloat
    let lineWidth: CGFloat
    let uiColour: UIColor
    let turning: Bool

    func makeUIView(context: Context) -> SpinningArcView { SpinningArcView() }

    func updateUIView(_ view: SpinningArcView, context: Context) {
        view.update(side: side, lineWidth: lineWidth, colour: uiColour, turning: turning)
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: SpinningArcView, context: Context) -> CGSize {
        CGSize(width: side, height: side)
    }
}

final class SpinningArcView: UIView {
    /// One turn, in seconds.
    static let turn: CFTimeInterval = 0.95
    /// The clock every arc turns on, so arcs made at different times, or rows
    /// a list reuses, stay in step.
    static let epoch = CACurrentMediaTime()
    private static let key = "turn"

    private let arc = CAShapeLayer()
    private var dynamicColour: UIColor = .label
    private var turning = false
    private var drawn: (side: CGFloat, lineWidth: CGFloat)?

    override init(frame: CGRect) {
        super.init(frame: frame)
        isUserInteractionEnabled = false
        arc.fillColor = nil
        arc.lineCap = .round
        layer.addSublayer(arc)
        registerForTraitChanges([UITraitUserInterfaceStyle.self, PaletteTrait.self, PureBlackTrait.self]) { (self: Self, _) in
            self.applyStrokeColor()
        }
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    private func applyStrokeColor() {
        arc.strokeColor = dynamicColour.resolvedColor(with: traitCollection).cgColor
    }

    func update(side: CGFloat, lineWidth: CGFloat, colour: UIColor, turning: Bool) {
        dynamicColour = colour
        applyStrokeColor()
        if drawn?.side != side || drawn?.lineWidth != lineWidth {
            drawn = (side, lineWidth)
            arc.bounds = CGRect(x: 0, y: 0, width: side, height: side)
            arc.lineWidth = lineWidth
            let radius = (side - lineWidth) / 2
            // Three quarters of a ring, its gap at the top, as the still arc.
            arc.path = UIBezierPath(
                arcCenter: CGPoint(x: side / 2, y: side / 2), radius: radius,
                startAngle: -.pi / 4, endAngle: -.pi / 4 + 3 * .pi / 2, clockwise: true
            ).cgPath
        }
        self.turning = turning
        turn()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        arc.position = CGPoint(x: bounds.midX, y: bounds.midY)
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        applyStrokeColor()
        turn()
    }

    /// Starts the turn where it should be, or stops it off screen and while still.
    private func turn() {
        let wanted = turning && window != nil
        let running = arc.animation(forKey: Self.key) != nil
        if wanted, !running {
            let spin = CABasicAnimation(keyPath: "transform.rotation.z")
            spin.fromValue = 0
            spin.toValue = 2 * Double.pi
            spin.duration = Self.turn
            spin.repeatCount = .infinity
            spin.timingFunction = CAMediaTimingFunction(name: .linear)
            spin.isRemovedOnCompletion = false
            spin.beginTime = arc.convertTime(Self.epoch, from: nil)
            spin.preferredFrameRateRange = CAFrameRateRange(minimum: 30, maximum: 60, preferred: 60)
            arc.add(spin, forKey: Self.key)
        } else if !wanted, running {
            arc.removeAnimation(forKey: Self.key)
        }
    }
}

/// A slow pulse for a mark whose computer is syncing, keeping a constant view
/// identity (never swapping `TimelineView` branches inside `List` cells); still with Reduce Motion.
private struct SyncPulse: ViewModifier {
    let active: Bool
    @Environment(\.accessibilityReduceMotion) private var still
    @State private var dimmed = false

    func body(content: Content) -> some View {
        let pulsing = active && !still
        content
            .opacity(pulsing && dimmed ? 0.35 : 1.0)
            .onAppear { applyPulse(pulsing) }
            .onChange(of: pulsing) { _, now in applyPulse(now) }
    }

    private func applyPulse(_ now: Bool) {
        if now {
            dimmed = false
            withAnimation(.easeInOut(duration: 0.6).repeatForever(autoreverses: true)) {
                dimmed = true
            }
        } else {
            withAnimation(.easeOut(duration: 0.15)) {
                dimmed = false
            }
        }
    }
}

/// Core Animation render-server pulsing blue lamp for active work/thinking blocks (`0%` main-thread CPU).
struct LivePulseDot: UIViewRepresentable {
    let active: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.scenePhase) private var scenePhase

    private static let key = "pulse"
    private static let epoch = CACurrentMediaTime()

    func makeUIView(context: Context) -> DotView {
        let view = DotView()
        view.isUserInteractionEnabled = false
        return view
    }

    func updateUIView(_ view: DotView, context: Context) {
        view.configure(active: active, animate: active && !reduceMotion && scenePhase == .active)
    }

    final class DotView: UIView {
        private let dot = CAShapeLayer()
        private var lastActive: Bool?

        override init(frame: CGRect) {
            super.init(frame: frame)
            layer.addSublayer(dot)
            registerForTraitChanges([UITraitUserInterfaceStyle.self, PaletteTrait.self, PureBlackTrait.self]) { (self: Self, _) in
                self.applyFillColor()
            }
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) { fatalError() }

        override func layoutSubviews() {
            super.layoutSubviews()
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            dot.frame = bounds
            dot.path = UIBezierPath(ovalIn: bounds).cgPath
            CATransaction.commit()
        }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            applyFillColor()
        }

        private func applyFillColor() {
            guard let active = lastActive else { return }
            let resolvedColor = (active ? UIColor(Theme.Palette.unread) : UIColor(Theme.Palette.subtle).withAlphaComponent(0.7))
                .resolvedColor(with: traitCollection)
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            dot.fillColor = resolvedColor.cgColor
            CATransaction.commit()
        }

        func configure(active: Bool, animate: Bool) {
            lastActive = active
            applyFillColor()

            let running = dot.animation(forKey: LivePulseDot.key) != nil
            if animate, !running {
                let pulse = CABasicAnimation(keyPath: "opacity")
                pulse.fromValue = 1.0
                pulse.toValue = 0.25
                pulse.duration = 0.75
                pulse.autoreverses = true
                pulse.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
                pulse.repeatCount = .infinity
                pulse.beginTime = LivePulseDot.epoch
                pulse.isRemovedOnCompletion = false
                pulse.preferredFrameRateRange = CAFrameRateRange(minimum: 20, maximum: 60, preferred: 30)
                dot.add(pulse, forKey: LivePulseDot.key)
            } else if !animate, running {
                dot.removeAnimation(forKey: LivePulseDot.key)
                dot.opacity = 1.0
            }
        }
    }
}

/// The desktop's mark for the thread that acts for the user, the Chief of
/// Staff: a person with a star. Genesis draws its
/// own, as on the desktop: three blades in a ring, on a 24-unit grid.
struct DelegateMark: View {
    @ScaledMetric(relativeTo: .footnote) private var side: CGFloat = 13
    @Environment(\.palette) private var palette

    var body: some View {
        Group {
            if palette == .genesis {
                let unit = (side + 3) / 24
                ZStack {
                    Circle().inset(by: 1.1 * unit).stroke(lineWidth: max(unit, 0.8))
                    Circle().inset(by: 3.8 * unit)
                        .stroke(style: StrokeStyle(lineWidth: max(0.7 * unit, 0.5), dash: [2.4 * unit, 1.5 * unit]))
                    Blades().fill()
                }
                .foregroundStyle(Theme.Palette.accent)
                .frame(width: side + 3, height: side + 3)
            } else {
                // A person in outline with a star where the right shoulder would be, on a 24-unit grid.
                PersonWithStar()
                    .stroke(Theme.Palette.accent, style: StrokeStyle(lineWidth: (side + 4) / 12, lineCap: .round, lineJoin: .round))
                    .frame(width: side + 4, height: side + 4)
            }
        }
        .accessibilityHidden(true)
    }

    private nonisolated struct PersonWithStar: Shape {
        func path(in rect: CGRect) -> Path {
            let unit = min(rect.width, rect.height) / 24
            func at(_ x: CGFloat, _ y: CGFloat) -> CGPoint { CGPoint(x: rect.minX + x * unit, y: rect.minY + y * unit) }
            var path = Path()
            path.addEllipse(in: CGRect(x: rect.minX + 8 * unit, y: rect.minY + 3 * unit, width: 8 * unit, height: 8 * unit))
            path.move(to: at(6, 21))
            path.addLine(to: at(6, 19))
            path.addQuadCurve(to: at(10, 15), control: at(6, 15))
            path.addLine(to: at(10.5, 15))
            let centre = CGPoint(x: 17.8, y: 18.3)
            for point in 0..<10 {
                let radius: CGFloat = point.isMultiple(of: 2) ? 4 : 1.9
                let angle = -CGFloat.pi / 2 + CGFloat(point) * .pi / 5
                let corner = at(centre.x + radius * cos(angle), centre.y + radius * sin(angle))
                if point == 0 { path.move(to: corner) } else { path.addLine(to: corner) }
            }
            path.closeSubpath()
            return path
        }
    }

    /// Genesis's three blades, each the one before it turned a third of the way round.
    private nonisolated struct Blades: Shape {
        func path(in rect: CGRect) -> Path {
            let unit = min(rect.width, rect.height) / 24
            var blade = Path()
            blade.move(to: CGPoint(x: 12.7, y: 11.3))
            blade.addLine(to: CGPoint(x: 12.7, y: 3.1))
            blade.addLine(to: CGPoint(x: 15.9, y: 4.95))
            blade.addLine(to: CGPoint(x: 15.9, y: 13.15))
            blade.closeSubpath()
            var path = Path()
            for turn in 0..<3 {
                let spin = CGAffineTransform(translationX: 12, y: 12)
                    .rotated(by: CGFloat(turn) * 2 * .pi / 3)
                    .translatedBy(x: -12, y: -12)
                path.addPath(blade.applying(spin))
            }
            return path.applying(CGAffineTransform(scaleX: unit, y: unit).concatenating(CGAffineTransform(translationX: rect.minX, y: rect.minY)))
        }
    }

}

/// The computer a thread runs on, as the desktop draws it: a laptop or a
/// server, struck through in red while it is offline.
struct HostGlyph: View {
    let name: String
    var online = true
    var tint: Color?
    var remote = false
    /// The phone is loading this computer's threads: the glyph pulses.
    var syncing = false
    @ScaledMetric(relativeTo: .caption) private var side: CGFloat = 12

    static func isLaptop(_ name: String) -> Bool {
        ["mac", "book", "studio"].contains { name.localizedCaseInsensitiveContains($0) }
    }

    /// Every thread runs remotely from the phone. HostGlyph.tsx uses the
    /// display name for the hue and HSL 55% / 45% for every peer.
    static func thread(_ name: String, online: Bool, syncing: Bool) -> HostGlyph {
        let hash = name.unicodeScalars.reduce(0) { ($0 * 31 + Int($1.utf16.first!)) % 360 }
        let hue = Double((hash + 25) % 360) / 360
        let tint = Color(hue: hue, saturation: 1.1 / 1.55, brightness: 0.45 * 1.55)
        return HostGlyph(name: name, online: online || syncing, tint: !online && syncing ? Theme.Palette.unread : tint, remote: true, syncing: syncing)
    }

    /// A computer's own muted colour, the same on every launch.
    static func tint(_ hostId: String) -> Color {
        let hash = hostId.utf8.reduce(UInt32(2_166_136_261)) { ($0 ^ UInt32($1)) &* 16_777_619 }
        return Theme.Palette.warp(Int(hash % 8))
    }

    var body: some View {
        Canvas { context, size in
            let unit = min(size.width, size.height) / 16
            func box(_ x: CGFloat, _ y: CGFloat, _ width: CGFloat, _ height: CGFloat) -> CGRect {
                CGRect(x: x * unit, y: y * unit, width: width * unit, height: height * unit)
            }
            let corner = CGSize(width: unit, height: unit)
            var lines = Path()
            if !remote && Self.isLaptop(name) {
                lines.addRoundedRect(in: box(2.5, 3.5, 11, 7), cornerSize: corner)
                lines.move(to: CGPoint(x: unit, y: 12.5 * unit))
                lines.addLine(to: CGPoint(x: 15 * unit, y: 12.5 * unit))
            } else {
                for y in [2.5, 9] as [CGFloat] {
                    lines.addRoundedRect(in: box(2.5, y, 11, 4.5), cornerSize: corner)
                    context.fill(Path(ellipseIn: box(4.1, y + 1.35, 1.8, 1.8)), with: .foreground)
                }
            }
            if !online {
                lines.move(to: CGPoint(x: 2 * unit, y: 14 * unit))
                lines.addLine(to: CGPoint(x: 14 * unit, y: 2 * unit))
            }
            context.stroke(lines, with: .foreground, style: StrokeStyle(lineWidth: 1.3 * unit, lineCap: .round))
        }
        .foregroundStyle(online ? (tint ?? Theme.Palette.muted).opacity(remote ? 1 : (tint == nil ? 0.6 : 0.85)) : Theme.Palette.error)
        .frame(width: side, height: side)
        .modifier(SyncPulse(active: syncing && online))
        .accessibilityHidden(true)
    }
}

/// How many things wait on the user, in the one amber.
struct NeedsBadge: View {
    let count: Int

    var body: some View {
        Text("\(count)")
            .font(Theme.Typeface.badge)
            .foregroundStyle(Theme.Palette.needsYouInk)
            .padding(.horizontal, 6)
            .frame(minWidth: 20, minHeight: 20)
            .background(Theme.Palette.needsYou, in: Capsule())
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
