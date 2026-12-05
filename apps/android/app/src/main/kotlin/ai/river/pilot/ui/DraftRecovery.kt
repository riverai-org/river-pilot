package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.DraftRecord
import ai.river.pilot.R
import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.ThreadKey
import android.content.ClipData
import android.content.ClipboardManager
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle

private val DraftRecord.actionId: String
    get() = if (isQueued) message ?: filename else "thread-${thread?.thread ?: filename}"

/** Opens one saved draft on demand. The conversation shows only edits to its missing queue rows. */
@Composable
internal fun DraftRecovery(
    model: AppModel,
    thread: ThreadKey? = null,
    visible: Set<String> = emptySet(),
) {
    val records by model.recoveredDrafts.collectAsStateWithLifecycle()
    val failed by model.messageDrafts.recoveryScanFailed.collectAsStateWithLifecycle()
    val rows =
        if (thread == null) records
        else records.filter { it.isQueued && it.thread == thread && it.message !in visible }
    if (rows.isEmpty() && (!failed || thread != null)) return
    var selected by rememberSaveable { mutableStateOf<String?>(null) }
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    Column {
        Text(
            stringResource(
                if (thread == null) R.string.draft_saved_drafts else R.string.draft_saved_edits
            ),
            style = MaterialTheme.typography.titleSmall,
        )
        for (record in rows) {
            val type =
                stringResource(
                    if (record.isQueued) R.string.draft_saved_edit else R.string.draft_thread_draft
                )
            val name =
                record.thread?.let { key ->
                    val host = hosts.firstOrNull { it.id == key.host }
                    listOf(host?.name ?: key.host, host?.thread(key.thread)?.title ?: key.thread)
                        .joinToString(stringResource(R.string.conversation_detail_separator))
                }
            val rowId = if (record.isQueued) "queued-${record.actionId}" else record.actionId
            TextButton(
                onClick = { selected = record.filename },
                modifier = Modifier.testTag("recovered-$rowId"),
            ) {
                Column {
                    Text(name ?: type)
                    if (name != null && thread == null)
                        Text(type, style = MaterialTheme.typography.bodySmall)
                }
            }
        }
        if (failed && thread == null) {
            Text(stringResource(R.string.draft_scan_failed))
            TextButton(onClick = model.messageDrafts::scan) {
                Text(stringResource(R.string.draft_retry))
            }
        }
    }
    rows
        .firstOrNull { it.filename == selected }
        ?.let { record ->
            val key = record.thread
            val host = hosts.firstOrNull { it.id == key?.host && it.online }
            val pictures =
                if (key != null && host != null) {
                    PictureSource(
                        model.store,
                        host.id,
                        host.thread(key.thread)?.cwd?.takeIf { it.isNotBlank() },
                    )
                } else null
            RecoveredDraftDialog(model, record, pictures) { selected = null }
        }
}

@Composable
private fun RecoveredDraftDialog(
    model: AppModel,
    record: DraftRecord,
    pictures: PictureSource?,
    close: () -> Unit,
) {
    val draft = remember(model, record.filename) { model.messageDrafts.editor(record) }
    DisposableEffect(draft) {
        draft.enter()
        onDispose { draft.leave() }
    }
    val id = record.actionId
    val label =
        stringResource(
            if (record.isQueued) R.string.draft_saved_edit else R.string.draft_thread_draft
        )
    val context = LocalContext.current
    var copyFailed by remember(draft) { mutableStateOf(false) }
    val request = if (draft.ready) draft.requestId else null
    AlertDialog(
        onDismissRequest = close,
        title = { Text(label) },
        text = {
            Column(Modifier.heightIn(max = 320.dp).verticalScroll(rememberScrollState())) {
                if (draft.ready) {
                    if (draft.text.isNotEmpty()) SelectionContainer { Text(draft.text) }
                    if (draft.attachments.isNotEmpty())
                        RecoveredAttachments(draft.attachments, pictures)
                    else if (draft.text.isEmpty()) Text(stringResource(R.string.draft_no_changes))
                } else if (draft.problem == null) Text(stringResource(R.string.work_loading))
                MessageDraftProblem(draft, showDiscard = false)
                if (copyFailed) Text(stringResource(R.string.draft_copy_failed))
            }
        },
        confirmButton = {
            TextButton(
                enabled = request != null && draft.text.isNotEmpty(),
                modifier = Modifier.testTag("copy-recovered-$id"),
                onClick = {
                    try {
                        context
                            .getSystemService(ClipboardManager::class.java)
                            .setPrimaryClip(ClipData.newPlainText(label, draft.text))
                        close()
                    } catch (failure: RuntimeException) {
                        copyFailed = true
                    }
                },
            ) {
                Text(stringResource(R.string.draft_copy))
            }
        },
        dismissButton = {
            Row {
                TextButton(onClick = close) { Text(stringResource(R.string.common_cancel)) }
                TextButton(
                    enabled = request != null || draft.canDiscardUnreadable,
                    modifier = Modifier.testTag("discard-recovered-$id"),
                    onClick = {
                        val discarded =
                            if (request == null) draft.discardUnreadable()
                            else draft.discardIfCurrent(request)
                        if (discarded) close()
                    },
                ) {
                    Text(
                        stringResource(
                            if (record.isQueued) R.string.draft_discard
                            else R.string.draft_discard_draft
                        )
                    )
                }
            }
        },
    )
}

/** Saved files live on the computer. Their names and paths remain available when it is offline. */
@Composable
private fun RecoveredAttachments(attachments: List<Attachment>, pictures: PictureSource?) {
    var preview by rememberSaveable { mutableStateOf<String?>(null) }
    for (attachment in attachments) {
        SelectionContainer {
            Column {
                Text(attachment.name, style = MaterialTheme.typography.labelLarge)
                if (attachment.path != attachment.name)
                    Text(attachment.path, style = MaterialTheme.typography.bodySmall)
            }
        }
        if (pictures != null && attachment.isImage && pictures.reads(attachment.path)) {
            if (preview == attachment.path)
                HostPicture(pictures, attachment.path, attachment.name, maxHeight = 160.dp)
            else
                TextButton(onClick = { preview = attachment.path }) {
                    Text(stringResource(R.string.draft_view_image))
                }
        }
    }
}
