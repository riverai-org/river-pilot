package ai.river.pilot.ui

import ai.river.pilot.R
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.addPathNodes
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp

/** Keep filters at the top. Only the final item uses the free space above the dock. */
internal object EmptyPageArrangement : Arrangement.Vertical {
    override fun Density.arrange(totalSize: Int, sizes: IntArray, outPositions: IntArray) {
        var top = 0
        sizes.forEachIndexed { i, height ->
            outPositions[i] = top
            top += height
        }
        if (sizes.isNotEmpty())
            outPositions[sizes.lastIndex] += ((totalSize - top).coerceAtLeast(0) * .42f).toInt()
    }
}

internal enum class EmptyArt(private val line: String, private val secondary: String = "") {
    PullRequests(
        "M7 17V3L3 7M7 3l4 4M9 19a2 2 0 1 1-4 0a2 2 0 1 1 4 0",
        "M7 8c0 4 12 1 12 9M21 19a2 2 0 1 1-4 0a2 2 0 1 1 4 0",
    ),
    Threads(
        "M4 3h11q2 0 2 2v8q0 2-2 2H7l-5 4V5q0-2 2-2M6 8h7",
        "M20 8q2 0 2 2v11l-5-3H12q-2 0-2-1",
    ),
    Backlog(
        "M10 20H5q-2 0-2-2V5q0-2 2-2h12q2 0 2 2v4M7 7h8M7 11h3",
        "M22 16a6 6 0 1 1-12 0a6 6 0 1 1 12 0M16 13v3l2 1",
    ),
    Archive("M3 3h18v5H3zM5 8v12h14V8", "M10 12h4"),
    Plans(
        "M3 5l2 2 3-4M11 5h10",
        "M11 12h10M11 19h7M7 12a2 2 0 1 1-4 0a2 2 0 1 1 4 0M7 19a2 2 0 1 1-4 0a2 2 0 1 1 4 0",
    ),
    Briefs("M3 4h13", "M3 10h18M3 15h18M3 20h14"),
    History("M3 5v6h6M3 11a9 9 0 1 1 2 7", "M12 7v5l3 2"),
    Search("M18 10a8 8 0 1 1-16 0a8 8 0 1 1 16 0M16 16l6 6", "M6 10q0-3 3-4"),
    Clear("M22 12a10 10 0 1 1-20 0a10 10 0 1 1 20 0M7.5 12l3 3 6-6"),
    Question("M22 12a10 10 0 1 1-20 0a10 10 0 1 1 20 0M9 9a3 3 0 1 1 4 3q-1 0-1 2M12 17v.2"),
    Offline("M2 2l20 20M3 9l2-1M7 13l2-1M11 17l1-.5M12 21v.1", "M8 5q8-2 14 3M12 10q4 0 6 2"),
    Retry("M19 9a8 8 0 1 0 1 6M19 3v6h-6");

    val image by lazy {
        val builder = ImageVector.Builder(name, 24.dp, 24.dp, 24f, 24f)
        fun stroke(data: String, opacity: Float) {
            builder.addPath(
                addPathNodes(data),
                stroke = SolidColor(Color.Black),
                strokeAlpha = opacity,
                strokeLineWidth = 1.5f,
                strokeLineCap = StrokeCap.Round,
                strokeLineJoin = StrokeJoin.Round,
            )
        }
        stroke(line, 1f)
        if (secondary.isNotEmpty()) stroke(secondary, .56f)
        builder.build()
    }
}

@Composable
private fun EmptyIllustration(art: EmptyArt, compact: Boolean) {
    val ink = if (art == EmptyArt.Clear) RiverPilotPalette.success else RiverPilotPalette.muted
    if (compact) {
        Box(
            Modifier.size(56.dp).background(RiverPilotPalette.tabHeader, CircleShape),
            contentAlignment = Alignment.Center,
        ) {
            Icon(art.image, null, Modifier.size(28.dp), tint = ink)
        }
        return
    }
    val shape = RoundedCornerShape(14.dp)
    val card = Modifier.size(72.dp, 66.dp)
    Box(Modifier.size(110.dp, 82.dp), contentAlignment = Alignment.BottomCenter) {
        for (side in listOf(-1, 1)) {
            Spacer(
                Modifier.offset(x = (side * 13).dp, y = (-7).dp)
                    .graphicsLayer { rotationZ = side * 12f }
                    .then(card)
                    .background(RiverPilotPalette.tabHeader, shape)
                    .border(1.dp, RiverPilotPalette.border.copy(alpha = .6f), shape)
            )
        }
        Box(
            card
                .shadow(
                    5.dp,
                    shape,
                    ambientColor = Color.Black.copy(alpha = .15f),
                    spotColor = Color.Black.copy(alpha = .15f),
                )
                .background(RiverPilotPalette.card, shape)
                .border(1.dp, RiverPilotPalette.border, shape),
            contentAlignment = Alignment.Center,
        ) {
            Icon(art.image, null, Modifier.size(38.dp), tint = ink)
        }
    }
}

@Composable
internal fun EmptyPage(
    art: EmptyArt,
    title: String,
    modifier: Modifier = Modifier,
    detail: String = "",
    compact: Boolean = false,
    retry: (() -> Unit)? = null,
    retryModifier: Modifier = Modifier,
) {
    Column(
        modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        EmptyIllustration(art, compact)
        Spacer(Modifier.height(if (compact) 14.dp else 20.dp))
        Text(
            title,
            Modifier.semantics { heading() },
            style = MaterialTheme.typography.titleLarge,
            color = RiverPilotPalette.ink,
            textAlign = TextAlign.Center,
        )
        if (detail.isNotEmpty())
            Text(
                detail,
                Modifier.widthIn(max = 280.dp).padding(top = 8.dp),
                style = MaterialTheme.typography.bodyMedium,
                color = RiverPilotPalette.muted,
                textAlign = TextAlign.Center,
            )
        if (retry != null) {
            Spacer(Modifier.height(12.dp))
            Button(onClick = retry, modifier = retryModifier.widthIn(min = 100.dp)) {
                Text(stringResource(R.string.inbox_retry))
            }
        }
    }
}

@Composable
internal fun LoadingPage(label: String, modifier: Modifier = Modifier) {
    Column(
        modifier.fillMaxWidth().padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        CircularProgressIndicator(
            Modifier.size(26.dp),
            strokeWidth = 2.5.dp,
            color = RiverPilotPalette.muted,
            trackColor = RiverPilotPalette.muted.copy(alpha = .22f),
        )
        Text(
            label,
            style = MaterialTheme.typography.bodyMedium,
            color = RiverPilotPalette.muted,
            textAlign = TextAlign.Center,
        )
    }
}
