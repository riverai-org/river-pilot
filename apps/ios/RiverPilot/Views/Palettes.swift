import SwiftUI
import UIKit

/// The desktop's themes on the phone. A theme is a palette: values for the
/// app's colours in a light and a dark, taken from the desktop's
/// `themes.css` and `style.css`. The phone's own colours are the default.
nonisolated enum PaletteID: String, CaseIterable, Identifiable, Sendable {
    case standard = "default"
    case riverPilot = "river-pilot"
    case sakura
    case clearwater
    case genesis = "sortie"

    static let key = "palette"

    var id: Self { self }

    var name: String {
        switch self {
        case .standard: "Default"
        case .riverPilot: "River Pilot"
        case .sakura: "Sakura"
        case .clearwater: "Clearwater"
        case .genesis: "Genesis"
        }
    }

    /// The desktop's colour variables for a mode, or none for the phone's own.
    fileprivate func colors(dark: Bool) -> DesktopColors? {
        switch self {
        case .standard: nil
        case .riverPilot: dark
            ? DesktopColors(canvas: 0x1c1c1c, sidebar: 0x161616, panel: 0x1a1a1a, surface: 0x242424, hover: 0x2c2c2c, selected: 0x303030,
                muted: 0xababab, subtle: 0x949494, border: 0x393939, control: 0x707070, accent: 0xe3e3e3, unread: 0x6aa9ff,
                error: 0xefac9b, warning: 0xdfbd7e, success: 0x7fc48a)
            : DesktopColors(canvas: 0xfafaf9, sidebar: 0xf0f0ee, panel: 0xf5f5f3, surface: 0xf7f7f5, hover: 0xe8e8e5, selected: 0xe5e5e1,
                muted: 0x595c57, subtle: 0x62645f, border: 0xdcded9, control: 0x878785, accent: 0x303030, unread: 0x2563eb,
                error: 0xa04635, warning: 0xa37a31, success: 0x3a7d44)
        case .sakura: dark
            ? DesktopColors(canvas: 0x100e10, sidebar: 0x0b0a0b, panel: 0x0d0c0d, surface: 0x1a171a, hover: 0x2b1622, selected: 0x4a1b34,
                muted: 0xeaa9c8, subtle: 0xc7849f, border: 0x4a2238, control: 0xb65585, accent: 0xff5fa9, unread: 0xff5fa9,
                error: 0xffa08c, warning: 0xf0c873, success: 0x9bdcab)
            : DesktopColors(canvas: 0xfff3f7, sidebar: 0xfbe0ea, panel: 0xfde9f0, surface: 0xfffafc, hover: 0xf7d3e0, selected: 0xf3c3d5,
                muted: 0x6b4057, subtle: 0x734a60, border: 0xf0c6d6, control: 0xb06e8c, accent: 0xb63174, unread: 0xb63174,
                error: 0xb8321f, warning: 0x7a5600, success: 0x2b6e3f)
        case .clearwater: dark
            ? DesktopColors(canvas: 0x1e1e20, sidebar: 0x1e1e20, panel: 0x1e1e20, surface: 0x27272a, hover: 0x2a2a2e, selected: 0x333338,
                muted: 0xb8bbc2, subtle: 0xa3a7b0, border: 0x2c2c30, control: 0x78787f, accent: 0xe3e3e3, unread: 0x78b8ff,
                error: 0xf79a8e, warning: 0xf2a63c, success: 0x5fc67f)
            : DesktopColors(canvas: 0xffffff, sidebar: 0xffffff, panel: 0xffffff, surface: 0xf5f6f8, hover: 0xf0f1f4, selected: 0xe6e8ec,
                muted: 0x4d535c, subtle: 0x5a606a, border: 0xebecf0, control: 0x7d828b, accent: 0x303030, unread: 0x0a63d6,
                error: 0xb3372b, warning: 0x8a4b00, success: 0x1a7741)
        case .genesis: dark
            ? DesktopColors(canvas: 0x050403, sidebar: 0x020201, panel: 0x040302, surface: 0x110b06, hover: 0x201406, selected: 0x241643,
                muted: 0xcdb9a0, subtle: 0xa39480, border: 0x26352f, control: 0x7d7466, accent: 0xff8a00, unread: 0x37e6a0,
                error: 0xff4f8b, warning: 0xffd21e, success: 0x37e6a0)
            : DesktopColors(canvas: 0xf6f4fb, sidebar: 0xebe5f8, panel: 0xf1edfa, surface: 0xffffff, hover: 0xd9cff0, selected: 0xc9b8f3,
                muted: 0x3d3156, subtle: 0x54476f, border: 0x9fd0b4, control: 0x4f7a63, accent: 0xb53800, unread: 0x00702f,
                error: 0xc4005e, warning: 0x7a5600, success: 0x00702f)
        }
    }
}

/// The app's colours a theme sets.
nonisolated enum PaletteRole: Sendable {
    case page, canvas, panel, card, surface, inset, pressed, code, border, controlBorder
    case muted, subtle, quiet, accent, unread, error, warning, success, bubble
}

/// One mode of a desktop theme, in the desktop's own variable names.
nonisolated private struct DesktopColors {
    let canvas, sidebar, panel, surface, hover, selected, muted, subtle, border, control, accent, unread, error, warning, success: UInt32

    /// The desktop variable that plays a phone colour's part: the thread list's
    /// ground is the desktop's sidebar, a conversation's is its canvas.
    func hex(_ role: PaletteRole) -> UInt32 {
        switch role {
        case .page: sidebar
        case .canvas, .card: canvas
        case .panel: panel
        case .surface: surface
        case .inset, .code: hover
        case .pressed, .bubble: selected
        case .border: border
        case .controlBorder: control
        case .muted: muted
        case .subtle, .quiet: subtle
        case .accent: accent
        case .unread: unread
        case .error: error
        case .warning: warning
        case .success: success
        }
    }
}

/// The theme as a UIKit trait, bridged from SwiftUI's environment, so a colour
/// resolves for the theme of the view that draws it, and changing it redraws them.
nonisolated struct PaletteTrait: UITraitDefinition {
    static let defaultValue = PaletteID.standard
    static let affectsColorAppearance = true
    static let name = "RiverPilotPalette"
}

nonisolated extension UITraitCollection {
    var palette: PaletteID { self[PaletteTrait.self] }
}

nonisolated extension UIMutableTraits {
    var palette: PaletteID {
        get { self[PaletteTrait.self] }
        set { self[PaletteTrait.self] = newValue }
    }
}

/// Whether dark grounds are true black, for an OLED screen.
nonisolated struct PureBlackTrait: UITraitDefinition {
    static let defaultValue = false
    static let affectsColorAppearance = true
    static let name = "RiverPilotPureBlack"
}

nonisolated extension UITraitCollection {
    var pureBlack: Bool { self[PureBlackTrait.self] }
}

nonisolated extension UIMutableTraits {
    var pureBlack: Bool {
        get { self[PureBlackTrait.self] }
        set { self[PureBlackTrait.self] = newValue }
    }
}

nonisolated struct PureBlackKey: UITraitBridgedEnvironmentKey {
    static let defaultValue = false
    static func read(from traitCollection: UITraitCollection) -> Bool { traitCollection.pureBlack }
    static func write(to mutableTraits: inout UIMutableTraits, value: Bool) { mutableTraits.pureBlack = value }
}

extension EnvironmentValues {
    var pureBlack: Bool {
        get { self[PureBlackKey.self] }
        set { self[PureBlackKey.self] = newValue }
    }
}

nonisolated extension PaletteRole {
    /// Its colour under pure black in dark, where it has one: the grounds go to
    /// black and what sits on them stays just off it, in every theme.
    var pureBlack: UInt32? {
        switch self {
        case .page, .canvas: 0x000000
        case .panel: 0x0B0B0D
        case .card: 0x0E0E11
        default: nil
        }
    }
}

nonisolated struct PaletteKey: UITraitBridgedEnvironmentKey {
    static let defaultValue = PaletteID.standard
    static func read(from traitCollection: UITraitCollection) -> PaletteID { traitCollection.palette }
    static func write(to mutableTraits: inout UIMutableTraits, value: PaletteID) { mutableTraits.palette = value }
}

extension EnvironmentValues {
    var palette: PaletteID {
        get { self[PaletteKey.self] }
        set { self[PaletteKey.self] = newValue }
    }
}

extension Theme {
    /// The desktop uses its text colour for the arc and the Mac palette
    /// for a default iPhone. The sidebar alone overrides warning marks.
    static let threadInkUI = threadUIColor { palette, dark in
        switch palette {
        case .standard, .clearwater: dark ? 0xededef : 0x17191c
        case .riverPilot: dark ? 0xe5e5e5 : 0x262626
        case .sakura: dark ? 0xfdf4f8 : 0x3b2030
        case .genesis: dark ? 0xffe6c4 : 0x0c0618
        }
    }
    static let threadMutedUI = threadUIColor { $0.colors(dark: $1)?.muted ?? ($1 ? 0xb8bbc2 : 0x4d535c) }
    static let threadSubtleUI = threadUIColor { $0.colors(dark: $1)?.subtle ?? ($1 ? 0xa3a7b0 : 0x5a606a) }
    static let threadWarningUI = threadUIColor { palette, dark in
        palette == .genesis ? (dark ? 0xff3d2e : 0xd10f1f) : (dark ? 0xeeb02e : 0xb07200)
    }

    static let threadInk = Color(uiColor: threadInkUI)
    static let threadMuted = Color(uiColor: threadMutedUI)
    static let threadSubtle = Color(uiColor: threadSubtleUI)
    static let threadWarning = Color(uiColor: threadWarningUI)

    nonisolated static func threadUIColor(_ value: @escaping @Sendable (PaletteID, Bool) -> UInt32) -> UIColor {
        UIColor { traits in
            let hex = value(traits.palette, traits.userInterfaceStyle == .dark)
            return UIColor(red: CGFloat(hex >> 16 & 0xFF) / 255, green: CGFloat(hex >> 8 & 0xFF) / 255, blue: CGFloat(hex & 0xFF) / 255, alpha: 1)
        }
    }

    /// Dynamic `UIColor` that follows the active `PaletteTrait` and `PureBlackTrait`.
    nonisolated static func themedUI(_ role: PaletteRole, _ standard: UIColor) -> UIColor {
        UIColor { traits in
            if traits.userInterfaceStyle == .dark, traits.pureBlack, let hex = role.pureBlack {
                return UIColor(red: CGFloat(hex >> 16 & 0xFF) / 255, green: CGFloat(hex >> 8 & 0xFF) / 255, blue: CGFloat(hex & 0xFF) / 255, alpha: 1)
            }
            guard let colors = traits.palette.colors(dark: traits.userInterfaceStyle == .dark) else {
                return standard.resolvedColor(with: traits)
            }
            let hex = colors.hex(role)
            return UIColor(red: CGFloat(hex >> 16 & 0xFF) / 255, green: CGFloat(hex >> 8 & 0xFF) / 255, blue: CGFloat(hex & 0xFF) / 255, alpha: 1)
        }
    }

    /// A colour that follows the theme, or `standard`, the phone's own, under the default one.
    nonisolated static func themed(_ role: PaletteRole, _ standard: UIColor) -> Color {
        Color(uiColor: themedUI(role, standard))
    }

}

extension Theme {
    /// Where the pure black choice is kept.
    nonisolated static let pureBlackKey = "pureBlack"
    /// Whether the list shows the count of threads that wait on the user. On unless the user turns it off.
    nonisolated static let showNeedsYouKey = "showNeedsYou"

    /// Sets each window's theme and light or dark at once. An override not yet
    /// set cannot be read, so a window's own traits say what it wears.
    static func wear(_ palette: PaletteID, pureBlack: Bool, scheme: ColorScheme?) {
        let style: UIUserInterfaceStyle = switch scheme {
        case .light: .light
        case .dark: .dark
        default: .unspecified
        }
        for case let scene as UIWindowScene in UIApplication.shared.connectedScenes {
            for window in scene.windows {
                if window.overrideUserInterfaceStyle != style { window.overrideUserInterfaceStyle = style }
                if window.traitCollection.palette != palette { window.traitOverrides.palette = palette }
                if window.traitCollection.pureBlack != pureBlack { window.traitOverrides.pureBlack = pureBlack }
            }
        }
    }
}
