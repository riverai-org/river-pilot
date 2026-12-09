package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.ActionFeedback
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp

// The same page, bubble and card swatches as the iOS conversation, including explicit dark appearance.
internal object ConversationColors {
    private val dark: Boolean @Composable get() = MaterialTheme.colorScheme.surface.luminance() < 0.5f
    val page: Color @Composable get() = if (dark) Color(0xFF0E0E0D) else Color(0xFFF3F2EE)
    val bubble: Color @Composable get() = if (dark) Color(0xFF242423) else Color(0xFFEBEAE5)
    val card: Color @Composable get() = if (dark) Color(0xFF181817) else Color(0xFFFDFCFA)
}

@Composable
internal fun TranscriptViewport(modifier: Modifier, listModifier: Modifier, list: LazyListState, showJump: Boolean, jump: () -> Unit, entries: LazyListScope.() -> Unit) {
    Box(modifier) {
        LazyColumn(listModifier.fillMaxSize(), state = list, contentPadding = PaddingValues(horizontal = 16.dp, vertical = 10.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp), content = entries)
        if (showJump) JumpToLatest(Modifier.align(Alignment.BottomEnd).padding(12.dp), jump)
    }
}

@Composable
private fun JumpToLatest(modifier: Modifier, onClick: () -> Unit) {
    Surface(modifier = modifier, shape = CircleShape, color = ConversationColors.card, shadowElevation = 2.dp,
        border = BorderStroke(0.5.dp, MaterialTheme.colorScheme.outlineVariant)) {
        IconButton(onClick = onClick, modifier = Modifier.testTag("jump-to-latest")) {
            Icon(painterResource(R.drawable.ic_thread_arrow_up), "Jump to latest", Modifier.size(18.dp).rotate(180f), tint = MaterialTheme.colorScheme.onSurface)
        }
    }
}

@Composable
internal fun ConversationComposer(
    text: String, onChange: (String) -> Unit, writtenAnswer: Boolean, editable: Boolean,
    canSend: Boolean, onSend: () -> Unit, stop: ActionFeedback?, canStop: Boolean, onStop: () -> Unit,
    /** Opens the file picker; null on a computer that takes no attachments, and while a question is being answered. */
    onAttach: (() -> Unit)? = null, canAttach: Boolean = false,
    /** Long-pressing Send while steering offers to queue the message for after the turn. */
    onSendAfterTurn: (() -> Unit)? = null,
) {
    val colors = MaterialTheme.colorScheme
    val placeholder = if (writtenAnswer) "Or answer in your own words…" else "Message…"
    var sendMenu by remember { mutableStateOf(false) }
    BoxWithConstraints(Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 6.dp)) {
        Surface(shape = RoundedCornerShape(25.dp), color = ConversationColors.card, contentColor = colors.onSurface,
            border = BorderStroke(0.5.dp, colors.outlineVariant), shadowElevation = 2.dp) {
            Row(Modifier.fillMaxWidth().heightIn(max = maxOf(RiverPilotMetrics.touchTarget, maxHeight / 2)).padding(4.dp),
                verticalAlignment = Alignment.Bottom, horizontalArrangement = Arrangement.spacedBy(2.dp)) {
                if (onAttach != null) IconButton(onClick = onAttach, enabled = canAttach, modifier = Modifier.testTag("attach")) {
                    Icon(Icons.Filled.Add, "Attach files", Modifier.size(20.dp))
                }
                BasicTextField(value = text, onValueChange = onChange, enabled = editable, maxLines = 6,
                    modifier = Modifier.weight(1f).heightIn(min = RiverPilotMetrics.touchTarget).testTag("composer")
                        .semantics { contentDescription = placeholder },
                    cursorBrush = SolidColor(colors.onSurface), textStyle = MaterialTheme.typography.bodyLarge.copy(color = colors.onSurface),
                    decorationBox = { field ->
                        Box(Modifier.padding(start = 12.dp, end = 4.dp, top = 8.dp, bottom = 8.dp), contentAlignment = Alignment.CenterStart) {
                            if (text.isEmpty()) Text(placeholder, color = colors.onSurfaceVariant, style = MaterialTheme.typography.bodyLarge)
                            field()
                        }
                    })
                if (stop != null) IconButton(onClick = onStop, enabled = canStop && stop.canSubmit,
                    modifier = Modifier.testTag("stop").semantics { contentDescription = stop.title("Stop", pending = "Stopping…") }) {
                    if (stop.canSubmit) Box(Modifier.size(15.dp).background(LocalContentColor.current, RoundedCornerShape(2.dp)))
                    else CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                }
                Box {
                    val sendLabel = if (writtenAnswer) "Send written answer" else "Send"
                    val sendModifier =
                        Modifier.size(RiverPilotMetrics.touchTarget)
                            .clip(CircleShape)
                            .combinedClickable(
                                enabled = canSend,
                                role = Role.Button,
                                onClickLabel = sendLabel,
                                onLongClickLabel = if (onSendAfterTurn != null) stringResource(R.string.conversation_queue_for_turn) else null,
                                onClick = onSend,
                                onLongClick = if (onSendAfterTurn != null) ({ sendMenu = true }) else null,
                            )
                            .testTag("send")
                    Box(sendModifier, contentAlignment = Alignment.Center) {
                        Box(Modifier.size(40.dp).background(if (canSend) colors.primary else colors.onSurface.copy(alpha = 0.07f), CircleShape),
                            contentAlignment = Alignment.Center) {
                            Icon(painterResource(R.drawable.ic_thread_arrow_up), sendLabel, Modifier.size(18.dp),
                                tint = if (canSend) colors.onPrimary else colors.onSurfaceVariant)
                        }
                    }
                    if (onSendAfterTurn != null) {
                        DropdownMenu(expanded = sendMenu && canSend, onDismissRequest = { sendMenu = false }) {
                            DropdownMenuItem(
                                text = { Text(stringResource(R.string.conversation_queue_for_turn)) },
                                onClick = {
                                    sendMenu = false
                                    onSendAfterTurn()
                                },
                                modifier = Modifier.testTag("send-menu-after-turn"),
                            )
                        }
                    }
                }
            }
        }
    }
}
