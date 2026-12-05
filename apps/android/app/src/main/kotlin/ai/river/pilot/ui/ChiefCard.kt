package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.ThreadRow
import ai.river.pilot.kit.mark
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

@Composable
internal fun ChiefCard(chief: ThreadRow, waitingCount: Int, onClick: () -> Unit) {
    val ink = RiverPilotPalette.ink
    val card = RiverPilotPalette.card
    val waiting =
        if (waitingCount > 0)
            pluralStringResource(R.plurals.chief_waiting_threads, waitingCount, waitingCount)
        else null
    val maxLines = if (LocalDensity.current.fontScale > 1f) Int.MAX_VALUE else 1
    Card(
        onClick = onClick,
        modifier =
            Modifier.fillMaxWidth().testTag("chief-card").semantics {
                if (waiting != null) stateDescription = waiting
            },
        shape = RoundedCornerShape(22.dp),
        colors =
            CardDefaults.cardColors(containerColor = lerp(card, ink, .06f), contentColor = ink),
        border = BorderStroke(.5.dp, RiverPilotPalette.border),
    ) {
        Row(
            Modifier.fillMaxWidth().padding(16.dp),
            horizontalArrangement = Arrangement.spacedBy(14.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                Modifier.size(46.dp).background(ink, CircleShape),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    painterResource(R.drawable.ic_chief),
                    null,
                    Modifier.size(19.dp),
                    tint = RiverPilotPalette.page,
                )
                Box(
                    Modifier.align(Alignment.BottomEnd)
                        .offset(x = 4.dp, y = 4.dp)
                        .background(card, CircleShape)
                        .padding(3.dp)
                ) {
                    StateMark(chief.mark, Modifier.padding(top = 2.dp), dimension = 13.sp)
                }
            }
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(
                    chief.thread.title.ifBlank { "Chief of Staff" },
                    style = MaterialTheme.typography.titleMedium,
                    maxLines = maxLines,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    chief.activity ?: "Runs your threads and tells you what needs you",
                    style = MaterialTheme.typography.bodySmall,
                    color = RiverPilotPalette.muted,
                    maxLines = maxLines,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            if (waitingCount > 0) {
                Box(
                    Modifier.clearAndSetSemantics {}
                        .heightIn(min = 24.dp)
                        .background(RiverPilotPalette.needsYou, CircleShape)
                        .padding(horizontal = 8.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        waitingCount.toString(),
                        color = RiverPilotPalette.needsYouInk,
                        style = MaterialTheme.typography.bodySmall,
                        fontWeight = FontWeight.Bold,
                    )
                }
            }
            Icon(
                Icons.AutoMirrored.Filled.KeyboardArrowRight,
                null,
                Modifier.size(16.dp),
                tint = RiverPilotPalette.subtle,
            )
        }
    }
}
