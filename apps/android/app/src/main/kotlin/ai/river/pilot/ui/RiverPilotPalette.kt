package ai.river.pilot.ui

import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance

/** Light and dark colors from the iOS asset catalog, following River Pilot's appearance setting. */
internal object RiverPilotPalette {
    @Composable
    private fun tone(light: Color, dark: Color) =
        if (MaterialTheme.colorScheme.surface.luminance() < 0.5f) dark else light

    val page: Color
        @Composable get() = ConversationColors.page

    val card: Color
        @Composable get() = ConversationColors.card

    val inset: Color
        @Composable get() = tone(Color(0xFFF0EFEB), Color(0xFF232322))

    val primaryText: Color
        @Composable get() = tone(Color.Black, Color.White)

    val ink: Color
        @Composable get() = tone(Color(0xFF1F1F1E), Color(0xFFEBE8E1))

    val border: Color
        @Composable get() = tone(Color(0x1C1E1E1C), Color(0x1CECEAE4))

    val muted: Color
        @Composable get() = tone(Color(0xFF595C57), Color(0xFFABABAB))

    val subtle: Color
        @Composable get() = tone(Color(0xFF8D8E89), Color(0xFF76756F))

    val quiet: Color
        @Composable get() = tone(Color(0x331B1B1A), Color(0x33ECEAE4))

    val error: Color
        @Composable get() = tone(Color(0xFFA04635), Color(0xFFEFAC9B))

    val success: Color
        @Composable get() = tone(Color(0xFF3A7D44), Color(0xFF7FC48A))

    val unread: Color
        @Composable get() = tone(Color(0xFF2563EB), Color(0xFF6AA9FF))

    val needsYou = Color(0xFFEEB02E)
    val needsYouInk = Color(0xFF3A2600)
}
