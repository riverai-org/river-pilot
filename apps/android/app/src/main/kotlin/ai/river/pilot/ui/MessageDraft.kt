package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.DraftProblem
import ai.river.pilot.MessageDraft
import ai.river.pilot.R
import ai.river.pilot.kit.ThreadKey
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner

/**
 * A null thread opens the new-message sheet's own editor. Its recipient can change independently.
 */
@Composable
internal fun rememberMessageDraft(
    model: AppModel,
    thread: ThreadKey?,
    recipient: ThreadKey?,
    queuedMessage: String? = null,
): MessageDraft {
    val draft = remember(model, thread, queuedMessage) { model.messageDraft(thread, queuedMessage) }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    DisposableEffect(draft, lifecycle) {
        draft.enter()
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_STOP) draft.save()
        }
        lifecycle.addObserver(observer)
        onDispose {
            lifecycle.removeObserver(observer)
            draft.leave()
        }
    }
    val request = draft.restoredRequestId
    LaunchedEffect(draft, recipient, request) {
        if (request != null && queuedMessage == null) {
            model.store.awaitRestoredMessage(recipient, request)
            draft.confirmed(request)
        }
    }
    return draft
}

@Composable
internal fun MessageDraftProblem(draft: MessageDraft, showDiscard: Boolean = true) {
    val message =
        when (draft.problem) {
            DraftProblem.Read -> R.string.draft_read_failed
            DraftProblem.Full -> R.string.draft_storage_full
            DraftProblem.Write -> R.string.draft_write_failed
            DraftProblem.Outstanding -> R.string.draft_waiting_to_save
            null -> return
        }
    Column(Modifier.fillMaxWidth().padding(horizontal = 12.dp)) {
        Text(stringResource(message), style = MaterialTheme.typography.bodySmall)
        Row {
            TextButton(onClick = draft::retry) { Text(stringResource(R.string.draft_retry)) }
            if (showDiscard && draft.canDiscardUnreadable) {
                TextButton(
                    onClick = { draft.discardUnreadable() },
                    modifier = Modifier.testTag("discard-unreadable-draft"),
                ) {
                    Text(stringResource(R.string.draft_discard_draft))
                }
            }
        }
    }
}
