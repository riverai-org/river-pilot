package ai.river.pilot.ui

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.indication
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.sizeIn
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.ripple
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.dropShadow
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.shadow.Shadow
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.DpOffset
import androidx.compose.ui.unit.dp

@Composable
internal fun ThreadFocusSwitch(needsOnly: Boolean, needsCount: Int, onChange: (Boolean) -> Unit) {
    Box(Modifier.fillMaxWidth()) {
        // The 40dp track sits inside a 48dp touch target. Both grow with the labels.
        Spacer(
            Modifier.matchParentSize()
                .padding(vertical = 4.dp)
                .background(RiverPilotPalette.primaryText.copy(alpha = .07f), CircleShape)
        )
        Row(
            Modifier.fillMaxWidth()
                .height(IntrinsicSize.Min)
                .padding(horizontal = 3.dp)
                .selectableGroup(),
            horizontalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            val segment = Modifier.weight(1f).fillMaxHeight()
            FocusSegment(
                "All",
                !needsOnly,
                segment.testTag("focus-all"),
                onClick = { onChange(false) },
            )
            FocusSegment(
                "Needs you",
                needsOnly,
                segment.testTag("focus-needs-you"),
                count = needsCount,
                onClick = { onChange(true) },
            )
        }
    }
}

@Composable
private fun FocusSegment(
    label: String,
    selected: Boolean,
    modifier: Modifier,
    count: Int? = null,
    onClick: () -> Unit,
) {
    val interactions = remember { MutableInteractionSource() }
    val selectedAlpha by
        animateFloatAsState(
            if (selected) 1f else 0f,
            animationSpec = MaterialTheme.motionScheme.fastEffectsSpec(),
            label = "Selected filter",
        )
    val ink = RiverPilotPalette.primaryText
    Box(
        modifier
            .heightIn(min = RiverPilotMetrics.touchTarget)
            .selectable(
                selected,
                interactionSource = interactions,
                indication = null,
                role = Role.RadioButton,
                onClick = onClick,
            )
            .semantics { if (count != null) contentDescription = "$label, $count" },
        contentAlignment = Alignment.Center,
    ) {
        val capsule = Modifier.matchParentSize().padding(vertical = 7.dp)
        Spacer(
            capsule
                .graphicsLayer { alpha = selectedAlpha }
                .dropShadow(
                    CircleShape,
                    Shadow(3.dp, Color.Black.copy(alpha = .1f), offset = DpOffset(0.dp, 1.dp)),
                )
                .background(RiverPilotPalette.card, CircleShape)
        )
        Spacer(capsule.clip(CircleShape).indication(interactions, ripple()))
        Row(
            Modifier.padding(horizontal = 4.dp, vertical = 7.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                label,
                Modifier.weight(1f, fill = false),
                style = MaterialTheme.typography.bodyMedium,
                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                color = if (selected) ink else RiverPilotPalette.muted,
                textAlign = TextAlign.Center,
            )
            if (count != null) {
                Box(
                    Modifier.sizeIn(minWidth = 20.dp, minHeight = 20.dp)
                        .background(ink.copy(alpha = .08f), CircleShape)
                        .padding(horizontal = 6.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        count.toString(),
                        style =
                            MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum"),
                        fontWeight = FontWeight.Bold,
                        color = RiverPilotPalette.muted,
                    )
                }
            }
        }
    }
}
