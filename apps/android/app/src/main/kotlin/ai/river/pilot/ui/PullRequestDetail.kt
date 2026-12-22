package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.CheckLog
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.HostedPR
import ai.river.pilot.kit.MergeAttempt
import ai.river.pilot.kit.MergeMethod
import ai.river.pilot.kit.MergeOutcome
import ai.river.pilot.kit.PullRequestCheck
import ai.river.pilot.kit.PullRequestCheck.Result
import ai.river.pilot.kit.PullRequestTarget
import ai.river.pilot.kit.ThreadMark
import ai.river.pilot.kit.badges
import ai.river.pilot.kit.checksResult
import ai.river.pilot.kit.githubPullRequest
import ai.river.pilot.kit.mergeObstacle
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.os.Build
import android.os.PersistableBundle
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext

/** Held above the lists: the result remains visible even when a merge removes the row. */
@Composable
internal fun PullRequestDetail(model: AppModel, opened: HostedPR, dismiss: () -> Unit) {
    val store = model.store
    val board = model.dashboard
    val hosts by store.hosts.collectAsStateWithLifecycle()
    val connection by store.connection.collectAsStateWithLifecycle()
    val connections by store.hostConnections.collectAsStateWithLifecycle()
    val pairings by model.pairingStatuses.collectAsStateWithLifecycle()
    val rows = model.dashboardRows()
    val generations by board.currentGenerations.collectAsStateWithLifecycle()
    val attempts by board.merges.collectAsStateWithLifecycle()
    val current =
        remember(rows, opened) {
            rows.firstOrNull {
                it.id == opened.id &&
                    it.hostId == opened.hostId &&
                    it.threadKey == opened.threadKey &&
                    it.pr.id == opened.pr.id
            }
        }
    val row = current ?: opened.copy(pr = opened.pr.copy(checkUnavailable = true))
    val pr = row.pr
    val owner = hosts.firstOrNull { it.id == row.threadKey.host }
    fun connected(id: String) =
        effectiveHostConnection(id, connection, connections, pairings) == ConnectionState.Open
    val online = owner?.hasCurrentSnapshot == true && connected(owner.id) && connected(row.hostId)
    val target =
        remember(current, online, hosts, connections, generations) {
            if (online && current != null) board.target(current, store) else null
        }
    val attempt =
        attempts[pr.url]?.takeIf {
            it.row.threadKey == row.threadKey && it.row.hostId == row.hostId
        }
    val legacy = board.allowsUntimedMerge(row)
    val expires = remember(pr.lastCheckedAt) { pr.expiration() }
    val fresh = legacy || freshChecks(expires)
    val obstacle =
        when {
            current == null ->
                "This pull request is no longer listed. Check GitHub for its current state."
            pr.mergeObstacle != null -> pr.mergeObstacle
            !online -> "Reconnect to the owning computer to merge or read logs."
            owner?.snapshot?.capabilities?.mergePr != true ->
                "Update River Pilot on the computer to merge or read logs."
            target == null -> "Waiting for a current dashboard."
            !fresh -> stringResource(R.string.pr_checks_expired)
            else -> null
        }
    val pages = model.prPages
    PullRequestDetailContent(
        row = row,
        pageIndex = pages.indexOf(opened),
        pageCount = pages.size,
        onPage = { model.pagePR(opened, it) },
        ownerName = owner?.name,
        target = target,
        obstacle = obstacle,
        attempt = attempt,
        logContent = { source, item -> CheckLogView(model, source, item) },
        dismiss = dismiss,
        openThread = {
            dismiss()
            if (model.route != row.threadKey) model.open(row.threadKey)
        },
        onMerge = { source, method ->
            // A tap can beat recomposition. The store rechecks the exact row and generations.
            fun stillConnected(id: String) =
                effectiveHostConnection(
                    id,
                    store.connection.value,
                    store.hostConnections.value,
                    model.pairingStatuses.value,
                ) == ConnectionState.Open
            if (
                model.selectedPR == opened &&
                    stillConnected(row.hostId) &&
                    stillConnected(row.threadKey.host) &&
                    (legacy || (expires != null && expires > System.currentTimeMillis()))
            ) {
                model.mergePR(source, method)
            }
        },
    )
}

@Composable
internal fun PullRequestDetailContent(
    row: HostedPR,
    pageIndex: Int,
    pageCount: Int,
    onPage: (Int) -> Unit,
    ownerName: String?,
    target: PullRequestTarget?,
    obstacle: String?,
    attempt: MergeAttempt?,
    logContent: @Composable (PullRequestTarget, PullRequestCheck) -> Unit,
    dismiss: () -> Unit,
    openThread: () -> Unit,
    onMerge: (PullRequestTarget, MergeMethod) -> Unit,
    copyText: (String, String, Boolean) -> Unit = prClipboard(),
    initialMethod: MergeMethod? = null,
    initialCheck: PullRequestCheck? = null,
) {
    val pr = row.pr
    val outcome = attempt?.outcome
    val canMerge = target != null && obstacle == null && attempt?.pending != true && outcome == null
    // Keep selection above both sheet windows, but never carry approval to new evidence.
    var choosing by remember(row.id, target, attempt, canMerge) { mutableStateOf(initialMethod) }
    // A periodic refresh changing only lastCheckedAt must not dismiss a loaded log.
    val details = pr.checkDetails.takeUnless { pr.checkUnavailable }
    var log by
        remember(row.id, target?.ownerGeneration, target?.sourceGeneration, details) {
            mutableStateOf(initialCheck.takeUnless { pr.checkUnavailable })
        }
    val check = log.takeIf { target != null }
    val listState = key(row.id) { rememberLazyListState() }
    val paging = pageIndex >= 0 && pageCount > 1
    PilotSheet(
        onDismiss = dismiss,
        dismissOnBack = check == null,
        containerColor = RiverPilotPalette.tabHeader,
    ) {
        BackHandler(enabled = check != null) { log = null }
        val showPager = paging && check == null
        DetailScaffold(
            onBack = { if (check == null) dismiss() else log = null },
            backTag = "pr-detail-done",
            title = {
                ReaderHeading(
                    if (check != null) "Failed steps"
                    else pr.title.ifBlank { stringResource(R.string.pr_detail_title) },
                    paged = showPager,
                )
            },
            actions = {
                if (showPager)
                    ReaderNavigation(ReaderKind.PullRequest, pageIndex, pageCount, onPage)
            },
        ) {
            if (check != null && target != null) {
                Column(Modifier.padding(pagePadding)) { logContent(target, check) }
                return@DetailScaffold
            }
            ReaderSource(pageIndex, pageCount) {
                val repo = pr.url.removePrefix("https://github.com/").substringBefore("/pull/")
                val number = pr.url.substringAfterLast("/pull/", "")
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        repo,
                        Modifier.weight(1f, fill = false),
                        style = MaterialTheme.typography.bodyMedium,
                        color = RiverPilotPalette.muted,
                        maxLines = 2,
                        overflow = androidx.compose.ui.text.style.TextOverflow.Ellipsis,
                    )
                    if (number.isNotEmpty())
                        Text(
                            "#$number",
                            style = MaterialTheme.typography.bodyMedium,
                            color = RiverPilotPalette.muted,
                        )
                }
            }
            val motion = if (paging) Modifier.readerPageMotion(pageIndex) else Modifier
            val checks =
                remember(details) { details.orEmpty().sortedBy { checkOrder.indexOf(it.result) } }
            key(row.id) {
                LazyColumn(
                    Modifier.fillMaxSize().then(motion).testTag("pr-detail"),
                    state = listState,
                    contentPadding =
                        PaddingValues(
                            start = RiverPilotMetrics.pageMargin,
                            end = RiverPilotMetrics.pageMargin,
                            bottom = 28.dp,
                        ),
                ) {
                    item {
                        if (outcome != MergeOutcome.Merged) {
                            FlowRow(
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                                verticalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Text(
                                    pr.state.lowercase().replaceFirstChar { it.uppercase() },
                                    Modifier.background(
                                            RiverPilotPalette.card.copy(alpha = .48f),
                                            CircleShape,
                                        )
                                        .padding(horizontal = 9.dp, vertical = 3.dp),
                                    style = MaterialTheme.typography.labelMedium,
                                    fontWeight = FontWeight.SemiBold,
                                    color = RiverPilotPalette.muted,
                                )
                                for (badge in pr.badges) BadgePill(badge)
                            }
                        }
                        if (pr.threadTitle.isNotBlank())
                            Text(
                                pr.threadTitle,
                                Modifier.padding(top = 8.dp),
                                maxLines = 2,
                                overflow = androidx.compose.ui.text.style.TextOverflow.Ellipsis,
                                style = MaterialTheme.typography.bodyMedium,
                                color = RiverPilotPalette.muted,
                            )
                    }
                    item {
                        SmallLabel(
                            "Checks",
                            Modifier.padding(start = 2.dp, top = 26.dp, bottom = 8.dp).semantics {
                                heading()
                            },
                        )
                    }
                    itemsIndexed(checks) { index, item ->
                        val canReadLog =
                            target != null &&
                                item.result == Result.Failed &&
                                !item.name.isNullOrBlank() &&
                                checks.singleOrNull { it.name == item.name } != null
                        CheckRow(item, index, index == checks.lastIndex, canReadLog) { log = item }
                    }
                    item {
                        Column(Modifier.padding(top = 4.dp, bottom = 26.dp)) {
                            when {
                                pr.checkUnavailable ->
                                    Caption("Open the pull request on GitHub to check its status.")
                                checks.isEmpty() && pr.checksResult == "passed" ->
                                    Text(
                                        stringResource(R.string.pr_checks_passed_summary),
                                        style = MaterialTheme.typography.bodyMedium,
                                        color = RiverPilotPalette.muted,
                                    )
                                else -> CheckSummary(checks)
                            }
                        }
                        if (outcome != null) {
                            Text(
                                outcome.label,
                                Modifier.testTag("pr-merge-result"),
                                color = RiverPilotPalette.success,
                            )
                        } else {
                            Button(
                                onClick = { choosing = MergeMethod.Squash },
                                enabled = canMerge,
                                modifier =
                                    Modifier.fillMaxWidth()
                                        .heightIn(min = RiverPilotMetrics.touchTarget)
                                        .testTag("pr-merge"),
                                colors =
                                    ButtonDefaults.buttonColors(
                                        containerColor = RiverPilotPalette.ink,
                                        contentColor = RiverPilotPalette.page,
                                        disabledContainerColor =
                                            RiverPilotPalette.ink.copy(alpha = .10f),
                                        disabledContentColor = RiverPilotPalette.muted,
                                    ),
                            ) {
                                Text(
                                    stringResource(
                                        if (attempt?.pending == true) R.string.pr_merging
                                        else R.string.pr_merge
                                    ),
                                    fontSize = 16.sp,
                                    fontWeight = FontWeight.SemiBold,
                                )
                            }
                            val caption =
                                obstacle
                                    ?: if (attempt?.pending == false)
                                        stringResource(R.string.pr_merge_unconfirmed)
                                    else null
                            if (caption != null)
                                Text(
                                    caption,
                                    Modifier.padding(top = 8.dp).testTag("pr-merge-caption"),
                                    color =
                                        if (obstacle == null) RiverPilotPalette.error
                                        else RiverPilotPalette.muted,
                                    style = MaterialTheme.typography.bodySmall,
                                    fontSize = 13.sp,
                                    lineHeight = 18.sp,
                                )
                        }
                        SheetGroup(
                            Modifier.padding(top = 26.dp)
                                .border(
                                    0.5.dp,
                                    RiverPilotPalette.colors.border,
                                    RoundedCornerShape(16.dp),
                                )
                        ) {
                            PrActionRow(
                                ThreadGlyph.Thread,
                                stringResource(R.string.pr_open_owner),
                                navigate = true,
                                onClick = openThread,
                            )
                            if (githubPullRequest(pr.url, pr.number)) {
                                HorizontalDivider(
                                    Modifier.padding(start = 44.dp),
                                    color = RiverPilotPalette.colors.border,
                                )
                                GithubLink(pr.url) { open ->
                                    PrActionRow(
                                        ThreadGlyph.Browser,
                                        stringResource(R.string.pr_open_browser),
                                        onClick = open,
                                    )
                                }
                                HorizontalDivider(
                                    Modifier.padding(start = 44.dp),
                                    color = RiverPilotPalette.colors.border,
                                )
                                CopyPrText(
                                    stringResource(R.string.pr_copy_link),
                                    pr.url,
                                    "pr-copy-link",
                                    asRow = true,
                                    copyText = copyText,
                                )
                            }
                        }
                    }
                }
            }
        }
    }
    val method = choosing
    if (method != null && target != null && canMerge) {
        MergeMethodSheet(
            target = target,
            computer = ownerName?.takeIf { it.isNotBlank() } ?: row.threadKey.host,
            method = method,
            onChoose = { choosing = it },
            onDismiss = { choosing = null },
            onConfirm = {
                // Consume the visible choice before dispatch, even on two taps in one frame.
                if (choosing == method) {
                    choosing = null
                    onMerge(target, method)
                }
            },
        )
    }
}

private val checkOrder = listOf(Result.Failed, Result.Pending, Result.Passed, Result.Skipped)

@Composable
private fun CheckSummary(checks: List<PullRequestCheck>) {
    if (checks.isEmpty()) {
        Caption("No individual checks listed.")
        return
    }
    val counts = remember(checks) { checks.groupingBy { it.result }.eachCount() }
    Text(
        counts.entries.joinToString(" · ") { "${it.value} ${it.key.name.lowercase()}" },
        Modifier.testTag("pr-check-summary"),
        style = MaterialTheme.typography.labelLarge,
        color = if (Result.Failed in counts) RiverPilotPalette.error else RiverPilotPalette.ink,
    )
}

@Composable
private fun CheckRow(
    check: PullRequestCheck,
    index: Int,
    last: Boolean,
    canReadLog: Boolean,
    readLog: () -> Unit,
) {
    // Keep the group lazy even on PRs with hundreds of checks.
    val top = if (index == 0) 16.dp else 0.dp
    val bottom = if (last) 16.dp else 0.dp
    val link = check.link?.takeIf { it.startsWith("https://github.com/") }
    Column(
        Modifier.clip(RoundedCornerShape(top, top, bottom, bottom))
            .background(RiverPilotPalette.card)
    ) {
        if (index > 0) SettingsDivider(start = 40.dp)
        if (link == null) CheckInfo(check, null)
        else GithubLink(link) { open -> CheckInfo(check, open) }
        if (check.result == Result.Failed) {
            TextButton(
                onClick = readLog,
                enabled = canReadLog,
                modifier = Modifier.padding(start = 28.dp).testTag("pr-check-$index"),
            ) {
                Text("View failed steps")
            }
        }
    }
}

@Composable
private fun CheckInfo(check: PullRequestCheck, open: (() -> Unit)?) {
    val result = check.result
    val failed = result == Result.Failed
    val tint =
        when (result) {
            Result.Failed -> RiverPilotPalette.error
            Result.Passed -> RiverPilotPalette.success
            Result.Pending -> RiverPilotPalette.ink
            Result.Skipped -> RiverPilotPalette.muted
        }
    val row =
        if (open != null)
            Modifier.clickable(
                role = Role.Button,
                onClickLabel = stringResource(R.string.pr_open_browser),
                onClick = open,
            )
        else Modifier.semantics(mergeDescendants = true) {}
    Row(
        row.fillMaxWidth()
            .heightIn(min = RiverPilotMetrics.touchTarget)
            .padding(horizontal = 14.dp, vertical = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        val icon = Modifier.size(18.dp)
        when (result) {
            Result.Failed -> Icon(Icons.Filled.Warning, null, icon, tint)
            Result.Passed -> Icon(Icons.Filled.Check, null, icon, tint)
            Result.Pending -> StateMark(ThreadMark.Running, icon, color = tint)
            Result.Skipped -> StateMark(ThreadMark.Quiet, icon, color = tint)
        }
        Column(Modifier.weight(1f)) {
            Text(
                check.name?.takeIf { it.isNotBlank() } ?: "Check",
                style = MaterialTheme.typography.bodyMedium,
                fontWeight = if (failed) FontWeight.Bold else FontWeight.Normal,
            )
            Text(
                result.name + if (check.required == true) " · Required" else "",
                style = MaterialTheme.typography.labelMedium,
                color = if (failed) tint else MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        if (open != null)
            Icon(ThreadGlyph.Next.image, null, Modifier.size(15.dp), tint = RiverPilotPalette.muted)
    }
}

@Composable
private fun prClipboard(): (String, String, Boolean) -> Unit {
    val context = LocalContext.current
    return { label, text, sensitive ->
        val clip = ClipData.newPlainText(label, text)
        if (sensitive && Build.VERSION.SDK_INT >= 33) {
            clip.description.extras =
                PersistableBundle().apply { putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true) }
        }
        context.getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
    }
}

@Composable
private fun PrActionRow(
    icon: ThreadGlyph,
    label: String,
    modifier: Modifier = Modifier,
    navigate: Boolean = false,
    onClick: () -> Unit,
) {
    Row(
        modifier
            .fillMaxWidth()
            .clickable(role = Role.Button, onClick = onClick)
            .heightIn(min = RiverPilotMetrics.touchTarget)
            .padding(horizontal = 14.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Icon(icon.image, null, Modifier.size(18.dp), tint = RiverPilotPalette.muted)
        Text(
            label,
            Modifier.weight(1f),
            style = MaterialTheme.typography.bodyLarge,
            fontSize = 17.sp,
        )
        if (navigate)
            Icon(ThreadGlyph.Next.image, null, Modifier.size(15.dp), tint = RiverPilotPalette.muted)
    }
}

@Composable
private fun CopyPrText(
    label: String,
    text: String,
    tag: String,
    sensitive: Boolean = false,
    asRow: Boolean = false,
    copyText: (String, String, Boolean) -> Unit,
) {
    var copied by remember(text) { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            delay(1500)
            copied = false
        }
    }
    val action = { copied = runCatching { copyText(label, text, sensitive) }.isSuccess }
    val title = if (copied) stringResource(R.string.message_code_copied) else label
    if (asRow) PrActionRow(ThreadGlyph.Link, title, Modifier.testTag(tag), onClick = action)
    else TextButton(onClick = action, modifier = Modifier.testTag(tag)) { Text(title) }
}

@Composable
private fun GithubLink(url: String, content: @Composable (open: () -> Unit) -> Unit) {
    val handler = LocalUriHandler.current
    var failed by remember(url) { mutableStateOf(false) }
    content { failed = runCatching { handler.openUri(url) }.isFailure }
    if (failed) SelectionContainer { Caption(url) }
}

@Composable
private fun MergeMethodSheet(
    target: PullRequestTarget,
    computer: String,
    method: MergeMethod,
    onChoose: (MergeMethod) -> Unit,
    onDismiss: () -> Unit,
    onConfirm: () -> Unit,
) {
    PilotSheet(onDismiss = onDismiss) {
        SheetHeader(
            title = "Merge pull request?",
            label = stringResource(R.string.common_cancel),
            onNavigate = onDismiss,
            navigationModifier = Modifier.testTag("pr-merge-cancel"),
        )
        Column(
            Modifier.weight(1f, fill = false)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Column {
                Text(target.row.pr.title, style = MaterialTheme.typography.titleSmall)
                Caption(target.row.pr.url)
            }
            Column(Modifier.selectableGroup()) {
                MergeMethods(method, grouped = true, onChoose = onChoose)
            }
            MergeWarning(computer)
            SheetAction(method.title, Modifier.testTag("pr-merge-confirm"), onClick = onConfirm)
        }
    }
}

@Composable
private fun MergeWarning(computer: String) {
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(stringResource(R.string.pr_merge_warning), style = MaterialTheme.typography.titleSmall)
        Caption(stringResource(R.string.pr_merge_consequences, computer))
    }
}

@Composable
private fun MergeMethods(method: MergeMethod, grouped: Boolean, onChoose: (MergeMethod) -> Unit) {
    for (choice in MergeMethod.entries) {
        val selected = method == choice
        val modifier =
            Modifier.selectable(selected, role = Role.RadioButton) { onChoose(choice) }
                .testTag("pr-method-${choice.wire}")
        if (grouped) {
            SheetChoiceRow(selected, modifier) {
                if (LocalDensity.current.fontScale <= 1.3f) {
                    val glyph =
                        when (choice) {
                            MergeMethod.Squash -> R.drawable.ic_pr_squash
                            MergeMethod.Rebase -> R.drawable.ic_pr_rebase
                            MergeMethod.Merge -> R.drawable.ic_pr_merge
                        }
                    Icon(painterResource(glyph), null, tint = RiverPilotPalette.muted)
                }
                MergeMethodLabel(choice, Modifier.weight(1f))
            }
        } else {
            Row(
                modifier.fillMaxWidth().heightIn(min = RiverPilotMetrics.touchTarget),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                RadioButton(selected = selected, onClick = null)
                MergeMethodLabel(choice, Modifier.padding(start = 8.dp, top = 8.dp, bottom = 8.dp))
            }
        }
    }
}

@Composable
private fun MergeMethodLabel(choice: MergeMethod, modifier: Modifier) {
    Column(modifier) {
        Text(choice.title, style = MaterialTheme.typography.titleSmall)
        Caption(
            stringResource(
                when (choice) {
                    MergeMethod.Squash -> R.string.pr_squash_history
                    MergeMethod.Rebase -> R.string.pr_rebase_history
                    MergeMethod.Merge -> R.string.pr_merge_history
                }
            )
        )
    }
}

@Composable
internal fun MergeConfirmation(
    target: PullRequestTarget,
    computer: String,
    onDismiss: () -> Unit,
    onConfirm: (MergeMethod) -> Unit,
) {
    var method by remember(target) { mutableStateOf(MergeMethod.Squash) }
    CompactDialog(
        onDismissRequest = onDismiss,
        title = "Merge pull request?",
        text = {
            Column(Modifier.selectableGroup()) {
                Text(target.row.pr.title)
                Caption(target.row.pr.url)
                Text(
                    stringResource(R.string.pr_merge_warning),
                    Modifier.padding(vertical = 8.dp),
                    fontWeight = FontWeight.Bold,
                )
                Text(stringResource(R.string.pr_merge_consequences, computer))
                MergeMethods(method, grouped = false) { method = it }
            }
        },
    ) {
        DialogAction("Cancel", onDismiss)
        DialogAction(
            method.title,
            { onConfirm(method) },
            Modifier.testTag("pr-merge-confirm"),
            primary = true,
        )
    }
}

@Composable
private fun CheckLogView(model: AppModel, target: PullRequestTarget, check: PullRequestCheck) {
    var log by remember { mutableStateOf<CheckLog?>(null) }
    var loading by remember { mutableStateOf(true) }
    LaunchedEffect(check) {
        try {
            log = model.dashboard.checkLog(target, check, model.store)
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            log = null
        } finally {
            loading = false
        }
    }
    val content = log
    if (loading) CircularProgressIndicator()
    else if (content == null || content.lines.isEmpty()) {
        Column(Modifier.verticalScroll(rememberScrollState())) {
            check.name?.let { Text(it, style = MaterialTheme.typography.titleSmall) }
            Caption("No log available for this check.")
            GithubLink(target.row.pr.url) { open ->
                TextButton(onClick = open) { Text("Open on GitHub") }
            }
        }
    } else CheckLogContent(content, check.name)
}

@Composable
internal fun CheckLogContent(
    content: CheckLog,
    checkName: String?,
    initialQuery: String = "",
    initialMatch: Int = 0,
    copy: (String, String, Boolean) -> Unit = prClipboard(),
) {
    LogSearch(content.lines, initialQuery, initialMatch, checkName) {
        if (content.truncated) Caption("Showing a shortened log.")
        val copyText = content.copyText
        if (copyText != null) {
            CopyPrText(
                stringResource(R.string.pr_copy_log),
                copyText,
                "pr-copy-log",
                sensitive = true,
                copyText = copy,
            )
        } else Caption(stringResource(R.string.pr_log_oversized))
    }
}

@Composable
internal fun LogSearch(
    lines: List<String>,
    initialQuery: String = "",
    initialMatch: Int = 0,
    checkName: String? = null,
    actions: (@Composable () -> Unit)? = null,
) {
    val state = rememberLazyListState()
    var query by remember { mutableStateOf(initialQuery) }
    val search = query.trim()
    fun matchingLines() = lines.indices.filter { lines[it].contains(search, ignoreCase = true) }
    var matches by
        remember(search) {
            mutableStateOf(
                if (search.isNotEmpty() && search == initialQuery) matchingLines() else emptyList()
            )
        }
    var selected by
        remember(search) {
            mutableIntStateOf(if (initialMatch in matches.indices) initialMatch else 0)
        }
    LaunchedEffect(search) {
        if (search.isNotEmpty() && search != initialQuery) {
            matches = withContext(Dispatchers.Default) { matchingLines() }
        }
    }
    val line = matches.getOrNull(selected)
    var offset by remember(line, search) { mutableIntStateOf(0) }
    val hasHeader = checkName != null || actions != null
    LaunchedEffect(line, search, offset, hasHeader) {
        if (line != null) state.scrollToItem(if (hasHeader) line + 1 else line, offset)
    }
    // Keep results visible even when the keyboard leaves less space than the search controls need.
    BoxWithConstraints(Modifier.fillMaxWidth()) {
        Column(Modifier.heightIn(max = maxHeight * 0.6f).verticalScroll(rememberScrollState())) {
            OutlinedTextField(
                query,
                { query = it.take(128) },
                Modifier.fillMaxWidth().testTag("pr-log-search"),
                singleLine = true,
                label = { Text("Find in log") },
            )
            if (query.isNotBlank())
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Caption(
                        if (matches.isEmpty()) "No matches"
                        else "${selected + 1} of ${matches.size}",
                        Modifier.weight(1f)
                            .testTag(if (matches.isEmpty()) "pr-log-no-match" else "pr-log-match"),
                    )
                    if (matches.isNotEmpty()) {
                        IconButton(
                            onClick = { selected = (selected + matches.size - 1) % matches.size }
                        ) {
                            Icon(
                                Icons.Filled.KeyboardArrowUp,
                                stringResource(R.string.pr_previous_match),
                            )
                        }
                        IconButton(onClick = { selected = (selected + 1) % matches.size }) {
                            Icon(
                                Icons.Filled.KeyboardArrowDown,
                                stringResource(R.string.pr_next_match),
                            )
                        }
                    }
                }
        }
    }
    SelectionContainer {
        LazyColumn(
            Modifier.fillMaxSize().testTag("pr-check-log"),
            state = state,
            contentPadding = PaddingValues(vertical = 8.dp),
        ) {
            // Job names can be much longer than the viewport at large reading sizes.
            if (hasHeader)
                item {
                    Column {
                        actions?.invoke()
                        if (checkName != null)
                            Text(
                                checkName,
                                Modifier.padding(bottom = 8.dp),
                                style = MaterialTheme.typography.titleSmall,
                            )
                    }
                }
            itemsIndexed(lines) { index, text ->
                val start = if (line == index) text.indexOf(search, ignoreCase = true) else -1
                val marked =
                    if (start < 0) AnnotatedString(text)
                    else
                        buildAnnotatedString {
                            append(text)
                            addStyle(
                                SpanStyle(
                                    background = RiverPilotPalette.needsYou,
                                    color = RiverPilotPalette.needsYouInk,
                                ),
                                start,
                                start + search.length,
                            )
                        }
                Text(
                    marked,
                    modifier =
                        if (start < 0) Modifier else Modifier.semantics { this.selected = true },
                    fontFamily = FontFamily.Monospace,
                    style = MaterialTheme.typography.bodyMedium,
                    color = RiverPilotPalette.ink,
                    onTextLayout = { layout ->
                        // A single wrapped line can be taller than the viewport.
                        if (start >= 0) {
                            offset = layout.getLineTop(layout.getLineForOffset(start)).toInt()
                        }
                    },
                )
            }
        }
    }
}
