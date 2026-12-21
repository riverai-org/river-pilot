package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.DraftRecord
import ai.river.pilot.R
import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.ThreadKey
import android.content.ClipData
import android.content.ClipboardManager
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.text.selection.SelectionContainer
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

/** A live composer owns its draft. A missing conversation can recover all its drafts here. */
@Composable
internal fun DraftRecovery(
    model: AppModel,
    thread: ThreadKey? = null,
    visible: Set<String>? = null,
) {
    val records by model.recoveredDrafts.collectAsStateWithLifecycle()
    val failed by model.messageDrafts.recoveryScanFailed.collectAsStateWithLifecycle()
    val rows =
        if (thread == null) records
        else
            records.filter {
                it.thread == thread && (visible == null || (it.isQueued && it.message !in visible))
            }
    if (rows.isEmpty() && (!failed || thread != null)) return
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    DraftRecoveryContent(rows, hosts, thread, visible, failed, model.messageDrafts::scan) {
        record,
        close ->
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
        RecoveredDraftDialog(model, record, pictures, close)
    }
}

@Composable
internal fun DraftRecoveryContent(
    rows: List<DraftRecord>,
    hosts: List<HostState>,
    thread: ThreadKey?,
    visible: Set<String>?,
    failed: Boolean,
    onRetry: () -> Unit,
    initialSelection: String? = null,
    dialog: @Composable (DraftRecord, () -> Unit) -> Unit,
) {
    var selected by rememberSaveable { mutableStateOf(initialSelection) }
    Column {
        if (thread != null) {
            Text(
                stringResource(
                    if (visible == null) R.string.draft_saved_drafts else R.string.draft_saved_edits
                ),
                style = MaterialTheme.typography.titleSmall,
            )
        }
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
                    Text(if (thread != null && visible == null) type else name ?: type)
                    if (name != null && thread == null)
                        Text(type, style = MaterialTheme.typography.bodySmall)
                }
            }
        }
        if (failed && thread == null) {
            Text(stringResource(R.string.draft_scan_failed))
            TextButton(onClick = onRetry) { Text(stringResource(R.string.draft_retry)) }
        }
    }
    rows
        .firstOrNull { it.filename == selected }
        ?.let { record -> dialog(record) { selected = null } }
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
    val context = LocalContext.current
    val request = if (draft.ready) draft.requestId else null
    RecoveredDraftContent(
        record = record,
        text = draft.text,
        attachments = draft.attachments,
        pictures = pictures,
        ready = draft.ready,
        loading = draft.problem == null,
        canCopy = request != null,
        canDiscard = request != null || draft.canDiscardUnreadable,
        onCopy = { label ->
            context
                .getSystemService(ClipboardManager::class.java)
                .setPrimaryClip(ClipData.newPlainText(label, draft.text))
        },
        onDiscard = {
            if (request == null) draft.discardUnreadable() else draft.discardIfCurrent(request)
        },
        close = close,
        problem = { MessageDraftProblem(draft, showDiscard = false) },
    )
}

@Composable
internal fun RecoveredDraftContent(
    record: DraftRecord,
    text: String,
    attachments: List<Attachment>,
    pictures: PictureSource?,
    ready: Boolean,
    loading: Boolean,
    canCopy: Boolean,
    canDiscard: Boolean,
    onCopy: (String) -> Unit,
    onDiscard: () -> Boolean,
    close: () -> Unit,
    problem: @Composable () -> Unit,
) {
    val id = record.actionId
    val label =
        stringResource(
            if (record.isQueued) R.string.draft_saved_edit else R.string.draft_thread_draft
        )
    var copyFailed by remember(record.filename) { mutableStateOf(false) }
    CompactDialog(
        onDismissRequest = close,
        title = label,
        text = {
            if (ready) {
                if (text.isNotEmpty()) SelectionContainer { Text(text) }
                if (attachments.isNotEmpty()) RecoveredAttachments(attachments, pictures)
                else if (text.isEmpty()) Text(stringResource(R.string.draft_no_changes))
            } else if (loading) Text(stringResource(R.string.work_loading))
            problem()
            if (copyFailed) Text(stringResource(R.string.draft_copy_failed))
        },
    ) {
        DialogAction(stringResource(R.string.common_cancel), close)
        DialogAction(
            stringResource(
                if (record.isQueued) R.string.draft_discard else R.string.draft_discard_draft
            ),
            enabled = canDiscard,
            modifier = Modifier.testTag("discard-recovered-$id"),
            destructive = true,
            onClick = { if (onDiscard()) close() },
        )
        DialogAction(
            stringResource(R.string.draft_copy),
            primary = true,
            enabled = canCopy && text.isNotEmpty(),
            modifier = Modifier.testTag("copy-recovered-$id"),
            onClick = {
                try {
                    onCopy(label)
                    close()
                } catch (failure: RuntimeException) {
                    copyFailed = true
                }
            },
        )
    }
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
