package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.Answer
import ai.river.pilot.kit.Question
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.dp

/** Each segment opens its question. Long batches scroll to keep each target at least 48 dp wide. */
@Composable
internal fun QuestionProgress(
    questions: List<Question>,
    answers: Map<String, Answer>,
    shown: Int,
    enabled: Boolean,
    onSelect: (Int) -> Unit,
) {
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        BoxWithConstraints(Modifier.weight(1f)) {
            val segmentWidth = maxOf(RiverPilotMetrics.touchTarget, maxWidth / questions.size)
            val list = rememberLazyListState()
            LaunchedEffect(shown) { list.scrollToItem(shown) }
            LazyRow(state = list, modifier = Modifier.fillMaxWidth().selectableGroup()) {
                items(questions.size, key = { questions[it].id }) { index ->
                    val answer = answers[questions[index].id]
                    val skipped = answer?.skipped == true
                    val answered = answer?.isComplete == true
                    val selected = index == shown
                    val position =
                        stringResource(R.string.question_position, index + 1, questions.size)
                    val status =
                        stringResource(
                            when {
                                skipped -> R.string.message_answer_skipped
                                answered -> R.string.question_answered
                                else -> R.string.question_unanswered
                            }
                        )
                    val ink =
                        when {
                            selected -> RiverPilotPalette.ink
                            answered || skipped -> RiverPilotPalette.ink.copy(alpha = 0.35f)
                            else -> RiverPilotPalette.quiet
                        }
                    Box(
                        Modifier.width(segmentWidth)
                            .height(RiverPilotMetrics.touchTarget)
                            .selectable(selected, enabled, Role.Tab) { onSelect(index) }
                            .semantics {
                                contentDescription = position
                                stateDescription = status
                            }
                            .padding(horizontal = 2.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Box(Modifier.fillMaxWidth().height(3.dp).background(ink, CircleShape))
                    }
                }
            }
        }
        Row(verticalAlignment = Alignment.CenterVertically) {
            IconButton(
                onClick = { onSelect((shown - 1 + questions.size) % questions.size) },
                enabled = enabled,
                modifier = Modifier.testTag("question-previous"),
            ) {
                Icon(
                    Icons.AutoMirrored.Filled.KeyboardArrowLeft,
                    stringResource(R.string.question_previous),
                )
            }
            Text(
                stringResource(R.string.question_progress, shown + 1, questions.size),
                Modifier.clearAndSetSemantics {},
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            IconButton(
                onClick = { onSelect((shown + 1) % questions.size) },
                enabled = enabled,
                modifier = Modifier.testTag("question-next"),
            ) {
                Icon(
                    Icons.AutoMirrored.Filled.KeyboardArrowRight,
                    stringResource(R.string.question_next_item),
                )
            }
        }
    }
}
