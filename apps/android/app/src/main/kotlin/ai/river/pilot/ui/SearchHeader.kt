package ai.river.pilot.ui

import ai.river.pilot.R
import androidx.activity.compose.BackHandler
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.wrapContentWidth
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusDirection
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.input.InputMode
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.lerp

internal class TabSearch(query: MutableState<String>, expanded: MutableState<Boolean>) {
    var query by query
    var expanded by expanded
    val activeQuery: String
        get() = if (expanded) query else ""
}

@Composable
internal fun rememberTabSearch(initialQuery: String = ""): TabSearch {
    val query = rememberSaveable { mutableStateOf(initialQuery) }
    val expanded = rememberSaveable { mutableStateOf(initialQuery.isNotEmpty()) }
    return remember { TabSearch(query, expanded) }
}

@Composable
internal fun SearchHeader(
    search: TabSearch,
    searchesDocuments: Boolean,
    controls: @Composable RowScope.() -> Unit,
) {
    val manager = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    val input = LocalInputModeManager.current
    // A return from a search result restores the field without reopening the keyboard.
    var focusOnOpen by remember { mutableStateOf(false) }
    fun close() {
        manager.clearFocus()
        focusOnOpen = false
        search.expanded = false
    }
    BackHandler(enabled = search.expanded, onBack = ::close)
    ExpandingSearch(
        expanded = search.expanded,
        inThread = false,
        open = {
            focusOnOpen = true
            search.expanded = true
        },
        field = {
            SearchInput(
                expanded = search.expanded,
                value = search.query,
                onValueChange = { search.query = it },
                placeholder = stringResource(R.string.tab_search),
                scope =
                    stringResource(
                        if (searchesDocuments) R.string.search_scope else R.string.search_detail
                    ),
                inThread = false,
                focusOnOpen = focusOnOpen,
                onSearch = {
                    // In keyboard mode clearing focus reselects the first field in the window.
                    if (input.inputMode == InputMode.Keyboard)
                        manager.moveFocus(FocusDirection.Next)
                    else manager.clearFocus()
                    keyboard?.hide()
                },
                close = {
                    search.query = ""
                    close()
                },
            )
            SideEffect { focusOnOpen = false }
        },
    ) {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            controls()
            Spacer(Modifier.size(RiverPilotMetrics.touchTarget))
        }
    }
}

@Composable
internal fun ThreadSearchHeader(
    find: ThreadFindSession,
    expanded: Boolean,
    enabled: Boolean,
    onFindingChange: (Boolean) -> Unit,
    controls: @Composable () -> Unit,
) {
    val manager = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    ExpandingSearch(
        expanded = expanded,
        inThread = true,
        enabled = enabled,
        open = { onFindingChange(true) },
        field = {
            val label = stringResource(R.string.find_in_thread)
            SearchInput(
                expanded = expanded,
                value = find.text,
                onValueChange = { find.text = it },
                placeholder = label,
                scope = label,
                inThread = true,
                focusOnOpen = true,
                onSearch = {
                    if (find.mode == FindViewMode.Chat) find.stepPrevious()
                    else {
                        manager.clearFocus()
                        keyboard?.hide()
                    }
                },
                close = {
                    manager.clearFocus()
                    find.clear()
                    onFindingChange(false)
                },
            )
        },
        controls = controls,
    )
}

@Composable
private fun ExpandingSearch(
    expanded: Boolean,
    inThread: Boolean,
    enabled: Boolean = true,
    open: () -> Unit,
    field: @Composable () -> Unit,
    controls: @Composable () -> Unit,
) {
    val progress by animateFloatAsState(if (expanded) 1f else 0f, tween(280), label = "searchWidth")
    val target = RiverPilotMetrics.touchTarget
    val closed = !expanded && progress == 0f
    val label = stringResource(if (inThread) R.string.find_in_thread else R.string.search_open)
    BoxWithConstraints(
        Modifier.fillMaxWidth().animateContentSize(tween(180), Alignment.Center),
        contentAlignment = Alignment.CenterEnd,
    ) {
        val full = maxWidth
        val start = target.coerceAtMost(full)
        val width = lerp(start, full, progress)
        val inset = if (inThread) lerp(target.coerceAtMost(full - start), 0.dp, progress) else 0.dp
        // Keep the title in place as it fades. Never let a tap pass through to a fading control.
        if (progress < .55f) {
            Box(
                Modifier.graphicsLayer { alpha = (1f - progress / .55f).coerceIn(0f, 1f) }
                    .then(if (closed) Modifier else Modifier.clearAndSetSemantics {})
            ) {
                controls()
                if (!closed)
                    Spacer(
                        Modifier.matchParentSize().pointerInput(Unit) {
                            awaitPointerEventScope {
                                while (true) awaitPointerEvent().changes.forEach { it.consume() }
                            }
                        }
                    )
            }
        }
        val radius = headerControlSize / 2
        val end = if (inThread) lerp(8.dp, radius, progress) else radius
        val shape = RoundedCornerShape(radius, end, end, radius)
        val tag = if (inThread) "find-in-thread" else "search-open"
        Box(
            Modifier.offset(x = -inset)
                .width(width)
                .height(target)
                .then(if (closed) Modifier else Modifier.testTag("search-capsule")),
            contentAlignment = Alignment.CenterStart,
        ) {
            val surface =
                if (closed)
                    Modifier.headerButtonSurface(
                            tag,
                            if (inThread) HeaderSlot.Start else HeaderSlot.Single,
                            open,
                            enabled,
                        )
                        .semantics { contentDescription = label }
                else
                    Modifier.padding(
                            start = headerInset,
                            end = if (inThread) lerp(1.dp, headerInset, progress) else headerInset,
                            top = headerInset,
                            bottom = headerInset,
                        )
                        .background(RiverPilotPalette.headerControl, shape)
            Box(Modifier.matchParentSize().then(surface))
            // Anchor the full-size editor to the moving magnifier. The trailing close button
            // comes into view last, without the placeholder sliding under the magnifier.
            if (!closed) {
                Box(
                    Modifier.matchParentSize()
                        .clip(shape)
                        .graphicsLayer { alpha = ((progress - .5f) * 2f).coerceIn(0f, 1f) }
                        .wrapContentWidth(Alignment.Start, unbounded = true)
                        .width(full)
                ) {
                    field()
                }
            }
            Box(
                Modifier.size(target).testTag("search-glyph"),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    painterResource(R.drawable.ic_header_search),
                    null,
                    Modifier.size(lerp(24.dp, 22.dp, progress)),
                    tint = lerp(LocalContentColor.current, RiverPilotPalette.muted, progress),
                )
            }
        }
    }
}

@Composable
private fun SearchInput(
    expanded: Boolean,
    value: String,
    onValueChange: (String) -> Unit,
    placeholder: String,
    scope: String,
    inThread: Boolean,
    focusOnOpen: Boolean,
    onSearch: () -> Unit,
    close: () -> Unit,
) {
    val focus = remember { FocusRequester() }
    LaunchedEffect(expanded) { if (expanded && focusOnOpen) focus.requestFocus() }
    var lastText by remember { mutableStateOf(value) }
    if (expanded) SideEffect { lastText = value }
    val displayText = if (expanded) value else lastText
    val style = MaterialTheme.typography.bodyLarge.copy(color = RiverPilotPalette.ink)
    BasicTextField(
        value = displayText,
        enabled = expanded,
        onValueChange = onValueChange,
        modifier =
            Modifier.fillMaxWidth()
                .height(RiverPilotMetrics.touchTarget)
                .focusRequester(focus)
                .then(
                    if (expanded)
                        Modifier.testTag(if (inThread) "find-field" else "search-field").semantics {
                            contentDescription = scope
                        }
                    else Modifier.clearAndSetSemantics {}
                ),
        singleLine = true,
        cursorBrush = SolidColor(RiverPilotPalette.ink),
        textStyle = style,
        keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, imeAction = ImeAction.Search),
        keyboardActions = KeyboardActions(onSearch = { onSearch() }),
    ) { field ->
        Row(verticalAlignment = Alignment.CenterVertically) {
            Spacer(Modifier.width(RiverPilotMetrics.touchTarget))
            Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
                if (displayText.isEmpty())
                    Text(
                        placeholder,
                        Modifier.clearAndSetSemantics {},
                        style = style,
                        color = RiverPilotPalette.muted,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                field()
            }
            IconButton(
                onClick = close,
                enabled = expanded,
                modifier =
                    if (expanded) Modifier.testTag(if (inThread) "find-done" else "search-close")
                    else Modifier,
            ) {
                Icon(
                    Icons.Filled.Close,
                    stringResource(R.string.search_close),
                    Modifier.size(20.dp),
                )
            }
        }
    }
}
