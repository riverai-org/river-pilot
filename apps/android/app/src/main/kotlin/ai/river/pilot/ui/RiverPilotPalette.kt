package ai.river.pilot.ui

import ai.river.pilot.PaletteChoice
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.graphics.luminance

/** The same palette drives the swatch, Material surfaces, and the custom list and chat chrome. */
internal data class PilotColors(
    val page: Color,
    val canvas: Color,
    val card: Color,
    val inset: Color,
    val selected: Color,
    val muted: Color,
    val subtle: Color,
    val border: Color,
    val accent: Color,
    val unread: Color,
    val error: Color,
    val success: Color,
    val control: Color = inset,
    val controlBorder: Color = border,
    val code: Color = inset,
    val ink: Color = if (canvas.luminance() < 0.5f) Color(0xFFEBE8E1) else Color(0xFF1F1F1E),
    val quiet: Color = if (canvas.luminance() < 0.5f) Color(0x33ECEAE4) else Color(0x331B1B1A),
) {
    fun material(base: ColorScheme) =
        base.copy(
            primary = accent,
            onPrimary = canvas,
            primaryContainer = selected,
            secondary = muted,
            onSecondary = canvas,
            secondaryContainer = selected,
            background = page,
            surface = canvas,
            surfaceTint = accent,
            surfaceVariant = card,
            onSurfaceVariant = muted,
            surfaceContainerLowest = canvas,
            surfaceContainerLow = card,
            surfaceContainer = card,
            surfaceContainerHigh = inset,
            surfaceContainerHighest = selected,
            outlineVariant = border,
            error = error,
        )
}

// As in Palettes.swift, the desktop sidebar is the thread list's ground and the canvas is chat's.
internal fun PaletteChoice.colors(dark: Boolean, pureBlack: Boolean): PilotColors {
    fun tone(light: Int, night: Int) = Color(0xFF000000.toInt() or if (dark) night else light)
    val colors =
        when (this) {
            // RiverPilot/Assets.xcassets/Theme on iOS. Selected is the user's bubble.
            PaletteChoice.Default ->
                PilotColors(
                    page = tone(0xEAECF1, 0x17181C),
                    canvas = tone(0xFFFFFF, 0x131417),
                    card = tone(0xFFFFFF, 0x1D1F24),
                    inset = tone(0xE6E8ED, 0x2C3038),
                    selected = tone(0xDFE3EC, 0x282C35),
                    muted = tone(0x4D535C, 0x989EA8),
                    subtle = tone(0x5A606A, 0x6E7480),
                    border = tone(0xDCDEE4, 0x24272F),
                    accent = tone(0x303030, 0xE3E3E3),
                    unread = tone(0x0A63D6, 0x78B8FF),
                    error = tone(0xB3372B, 0xF79A8E),
                    success = tone(0x1A7741, 0x5FC67F),
                    control = tone(0xF3F4F7, 0x23262C),
                    controlBorder = tone(0x7D828B, 0x5A5E68),
                    code = tone(0xEFF1F5, 0x1E2127),
                    ink = tone(0x17191C, 0xE1E3E8),
                    quiet = tone(0x17191C, 0xE1E3E8).copy(alpha = 0.2f),
                )
            PaletteChoice.RiverPilot ->
                PilotColors(
                    page = tone(0xF0F0EE, 0x161616),
                    canvas = tone(0xFAFAF9, 0x1C1C1C),
                    card = tone(0xF7F7F5, 0x242424),
                    inset = tone(0xE8E8E5, 0x2C2C2C),
                    selected = tone(0xE5E5E1, 0x303030),
                    muted = tone(0x595C57, 0xABABAB),
                    subtle = tone(0x62645F, 0x949494),
                    border = tone(0xDCDED9, 0x393939),
                    accent = tone(0x303030, 0xE3E3E3),
                    unread = tone(0x2563EB, 0x6AA9FF),
                    error = tone(0xA04635, 0xEFAC9B),
                    success = tone(0x3A7D44, 0x7FC48A),
                )
            PaletteChoice.Sakura ->
                PilotColors(
                    page = tone(0xFBE0EA, 0x0B0A0B),
                    canvas = tone(0xFFF3F7, 0x100E10),
                    card = tone(0xFFFAFC, 0x1A171A),
                    inset = tone(0xF7D3E0, 0x2B1622),
                    selected = tone(0xF3C3D5, 0x4A1B34),
                    muted = tone(0x6B4057, 0xEAA9C8),
                    subtle = tone(0x734A60, 0xC7849F),
                    border = tone(0xF0C6D6, 0x4A2238),
                    accent = tone(0xB63174, 0xFF5FA9),
                    unread = tone(0xB63174, 0xFF5FA9),
                    error = tone(0xB8321F, 0xFFA08C),
                    success = tone(0x2B6E3F, 0x9BDCAB),
                )
            PaletteChoice.Clearwater ->
                PilotColors(
                    page = tone(0xFFFFFF, 0x1E1E20),
                    canvas = tone(0xFFFFFF, 0x1E1E20),
                    card = tone(0xF5F6F8, 0x27272A),
                    inset = tone(0xF0F1F4, 0x2A2A2E),
                    selected = tone(0xE6E8EC, 0x333338),
                    muted = tone(0x4D535C, 0xB8BBC2),
                    subtle = tone(0x5A606A, 0xA3A7B0),
                    border = tone(0xEBECF0, 0x2C2C30),
                    accent = tone(0x303030, 0xE3E3E3),
                    unread = tone(0x0A63D6, 0x78B8FF),
                    error = tone(0xB3372B, 0xF79A8E),
                    success = tone(0x1A7741, 0x5FC67F),
                )
            PaletteChoice.Genesis ->
                PilotColors(
                    page = tone(0xEBE5F8, 0x020201),
                    canvas = tone(0xF6F4FB, 0x050403),
                    card = tone(0xFFFFFF, 0x110B06),
                    inset = tone(0xD9CFF0, 0x201406),
                    selected = tone(0xC9B8F3, 0x241643),
                    muted = tone(0x3D3156, 0xCDB9A0),
                    subtle = tone(0x54476F, 0xA39480),
                    border = tone(0x9FD0B4, 0x26352F),
                    accent = tone(0xB53800, 0xFF8A00),
                    unread = tone(0x00702F, 0x37E6A0),
                    error = tone(0xC4005E, 0xFF4F8B),
                    success = tone(0x00702F, 0x37E6A0),
                )
        }
    return if (dark && pureBlack)
        colors.copy(page = Color.Black, canvas = Color.Black, card = Color(0xFF0E0E11))
    else colors
}

internal val LocalPilotColors = staticCompositionLocalOf<PilotColors?> { null }

internal object RiverPilotPalette {
    private val defaultLight = PaletteChoice.Default.colors(false, false)
    private val defaultDark = PaletteChoice.Default.colors(true, false)

    private val dark: Boolean
        @Composable get() = MaterialTheme.colorScheme.surface.luminance() < 0.5f

    val colors: PilotColors
        @Composable get() = LocalPilotColors.current ?: if (dark) defaultDark else defaultLight

    val page: Color
        @Composable get() = colors.page

    val tabHeader: Color
        @Composable get() = if (page == colors.canvas) inset else page

    val headerControl: Color
        @Composable
        get() =
            when {
                tabHeader.luminance() >= 0.5f -> Color.White
                tabHeader == inset -> card
                else -> inset
            }

    val tabBody: Color
        @Composable get() = if (dark) colors.canvas else lerp(page, colors.canvas, 0.72f)

    val card: Color
        @Composable get() = colors.card

    val inset: Color
        @Composable get() = colors.inset

    val primaryText: Color
        @Composable get() = if (dark) Color.White else Color.Black

    val ink: Color
        @Composable get() = colors.ink

    val border: Color
        @Composable get() = colors.border

    val muted: Color
        @Composable get() = colors.muted

    val subtle: Color
        @Composable get() = colors.subtle

    val quiet: Color
        @Composable get() = colors.quiet

    val error: Color
        @Composable get() = colors.error

    val success: Color
        @Composable get() = colors.success

    val unread: Color
        @Composable get() = colors.unread

    val needsYouMark: Color
        @Composable get() = if (dark) needsYou else Color(0xFFB07200)

    val needsYou = Color(0xFFEEB02E)
    val needsYouInk = Color(0xFF3A2600)
    val warning: Color
        @Composable get() = if (dark) Color(0xFFF2A63C) else Color(0xFF8A4B00)

    val panel: Color
        @Composable get() = if (dark) Color(0xFF16171B) else Color(0xFFF5F6F9)
}
