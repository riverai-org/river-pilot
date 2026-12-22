package ai.river.pilot.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material3.BottomSheetDefaults
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.ModalBottomSheetProperties
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableIntState
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.layout
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.LocalLifecycleOwner

// Nested sheets live in separate windows. Keep the root pairing prompt above all of them.
internal val LocalSheetCount = staticCompositionLocalOf<MutableIntState?> { null }

/** The caller owns scrolling and any nested navigation. Never put a lazy list in a scroll view. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun PilotSheet(
    onDismiss: () -> Unit,
    expandable: Boolean = false,
    locked: Boolean = false,
    dismissOnBack: Boolean = true,
    fillViewport: Boolean = false,
    containerColor: Color = RiverPilotPalette.colors.canvas,
    edgeToEdge: Boolean = false,
    content: @Composable ColumnScope.() -> Unit,
) {
    LocalSheetCount.current?.let { count ->
        DisposableEffect(count) {
            count.intValue++
            onDispose { count.intValue-- }
        }
    }
    val owner = LocalLifecycleOwner.current
    val density = LocalDensity.current
    val height = LocalWindowInfo.current.containerSize.height
    val medium =
        expandable && height >= with(density) { (640.dp * fontScale.coerceAtLeast(1f)).roundToPx() }
    val states =
        if (medium) setOf(SheetValue.Hidden, SheetValue.PartiallyExpanded, SheetValue.Expanded)
        else setOf(SheetValue.Hidden, SheetValue.Expanded)
    val state = rememberBottomSheetState(SheetValue.Hidden, states)
    ModalBottomSheet(
        onDismissRequest = { if (!locked) onDismiss() },
        sheetState = state,
        sheetGesturesEnabled = !locked,
        properties =
            ModalBottomSheetProperties(
                shouldDismissOnBackPress = !locked && dismissOnBack,
                shouldDismissOnClickOutside = !locked,
            ),
        shape = RoundedCornerShape(topStart = 36.dp, topEnd = 36.dp),
        scrimColor = Color.Black.copy(alpha = 0.50f),
        // Keep Material's expand/collapse accessibility actions without the visible grabber.
        dragHandle = { if (!edgeToEdge) Spacer(Modifier.width(48.dp).height(4.dp)) },
        contentWindowInsets = {
            if (edgeToEdge) WindowInsets(0, 0, 0, 0) else BottomSheetDefaults.modalWindowInsets
        },
        containerColor = containerColor,
        contentColor = RiverPilotPalette.ink,
    ) {
        val keyboard = WindowInsets.ime.getBottom(density) > 0
        LaunchedEffect(keyboard, state.currentValue) {
            if (keyboard && state.currentValue == SheetValue.PartiallyExpanded) state.expand()
        }
        CompositionLocalProvider(
            LocalDensity provides density,
            LocalLifecycleOwner provides owner,
        ) {
            if (medium && fillViewport) {
                // Material translates the whole sheet. Keep its anchors stable, but measure
                // reverse lists and pinned actions against the portion above the bottom edge.
                Column(
                    Modifier.layout { measurable, constraints ->
                        val full = constraints.maxHeight
                        val offset =
                            if (state.hasExpandedState) state.requireOffset().toInt() else 0
                        val visible = (full - offset).coerceIn(0, full)
                        val body =
                            measurable.measure(constraints.copy(minHeight = 0, maxHeight = visible))
                        layout(body.width, full) { body.place(0, 0) }
                    },
                    content = content,
                )
            } else content()
        }
    }
}

@Composable
internal fun SheetHeader(
    title: String,
    onNavigate: () -> Unit,
    modifier: Modifier = Modifier,
    label: String = "Close",
    enabled: Boolean = true,
    navigationModifier: Modifier = Modifier,
    titleModifier: Modifier = Modifier,
    trailing: (@Composable () -> Unit)? = null,
) {
    BoxWithConstraints(
        modifier.fillMaxWidth().padding(start = 26.dp, end = 16.dp, top = 6.dp, bottom = 6.dp)
    ) {
        val stacked = maxWidth < 200.dp * LocalDensity.current.fontScale
        val headingText: @Composable (Modifier) -> Unit = { layout ->
            Text(
                title,
                layout.then(titleModifier).semantics { heading() },
                color = RiverPilotPalette.ink,
                style = MaterialTheme.typography.titleLarge,
                fontSize = 21.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
        }
        Column {
            Row(
                Modifier.fillMaxWidth().heightIn(min = 56.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                if (stacked) Spacer(Modifier.weight(1f)) else headingText(Modifier.weight(1f))
                TextButton(
                    onClick = onNavigate,
                    enabled = enabled,
                    contentPadding = PaddingValues(horizontal = 10.dp),
                    modifier = navigationModifier.heightIn(min = RiverPilotMetrics.touchTarget),
                ) {
                    Text(label)
                }
                trailing?.invoke()
            }
            if (stacked) headingText(Modifier.fillMaxWidth())
        }
    }
}

@Composable
internal fun CenteredSheetHeader(
    title: String,
    label: String,
    onNavigate: () -> Unit,
    modifier: Modifier = Modifier,
    leading: Boolean = false,
    enabled: Boolean = true,
) {
    BoxWithConstraints(Modifier.fillMaxWidth().padding(horizontal = 14.dp, vertical = 8.dp)) {
        val side = 86.dp * LocalDensity.current.fontScale.coerceAtLeast(1f)
        val stacked = maxWidth < side * 2 + 116.dp
        val button: @Composable () -> Unit = {
            TextButton(
                onClick = onNavigate,
                enabled = enabled,
                modifier = modifier.heightIn(min = RiverPilotMetrics.touchTarget),
                shape = CircleShape,
                colors =
                    ButtonDefaults.textButtonColors(
                        containerColor = RiverPilotPalette.card,
                        contentColor = RiverPilotPalette.ink,
                    ),
                border = BorderStroke(0.5.dp, RiverPilotPalette.colors.border),
                contentPadding = PaddingValues(horizontal = 16.dp),
            ) {
                Text(label, style = MaterialTheme.typography.bodyLarge)
            }
        }
        Column {
            Row(
                Modifier.fillMaxWidth(),
                horizontalArrangement = if (leading) Arrangement.Start else Arrangement.End,
            ) {
                button()
            }
            if (stacked)
                Text(
                    title,
                    Modifier.fillMaxWidth().semantics { heading() },
                    textAlign = TextAlign.Center,
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.SemiBold,
                )
        }
        if (!stacked) {
            Text(
                title,
                Modifier.align(Alignment.Center).padding(horizontal = side).semantics { heading() },
                textAlign = TextAlign.Center,
                style = MaterialTheme.typography.titleMedium,
                fontSize = 17.sp,
                fontWeight = FontWeight.SemiBold,
            )
        }
    }
}

@Composable
internal fun SheetAction(
    label: String,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    onClick: () -> Unit,
) {
    Button(
        onClick = onClick,
        enabled = enabled,
        modifier = modifier.fillMaxWidth().heightIn(min = RiverPilotMetrics.touchTarget),
    ) {
        Text(label, textAlign = TextAlign.Center)
    }
}

@Composable
internal fun SheetChoiceRow(
    selected: Boolean,
    modifier: Modifier,
    selectionLabel: String? = null,
    content: @Composable RowScope.() -> Unit,
) {
    Row(
        Modifier.fillMaxWidth()
            .clip(RoundedCornerShape(16.dp))
            .background(
                if (selected) RiverPilotPalette.ink.copy(alpha = 0.1f) else Color.Transparent
            )
            .then(modifier)
            .heightIn(min = 64.dp)
            .padding(horizontal = 12.dp, vertical = 10.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        content()
        if (selected)
            Icon(
                Icons.Filled.Check,
                selectionLabel,
                Modifier.size(22.dp),
                tint = RiverPilotPalette.ink,
            )
    }
}

@Composable
internal fun SheetGroup(
    modifier: Modifier = Modifier,
    content: @Composable ColumnScope.() -> Unit,
) {
    Surface(
        modifier.fillMaxWidth(),
        shape = RoundedCornerShape(16.dp),
        color = RiverPilotPalette.card,
        contentColor = RiverPilotPalette.ink,
    ) {
        Column(content = content)
    }
}
