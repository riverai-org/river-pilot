package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.Attention
import ai.river.pilot.kit.Inline
import ai.river.pilot.kit.MarkdownBlock
import ai.river.pilot.kit.MarkdownParser
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.owner
import android.content.ClipData
import android.content.ClipboardManager
import android.os.Build
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.MaterialExpressiveTheme
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.ProvideTextStyle
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.delay

internal object RiverPilotMetrics {
    val pageMargin = 20.dp
    val touchTarget = 48.dp
    val topBarHeight = 52.dp
}

// Default iOS Dynamic Type sizes and leading from River Pilot/Views/Theme.swift, using Android's
// system face and sp so the user's font size and Android's accessibility scaling still apply.
private fun type(size: Int, leading: Int, weight: FontWeight = FontWeight.Normal) =
    TextStyle(fontSize = size.sp, lineHeight = leading.sp, fontWeight = weight)

private val riverPilotTypography = Typography(
    fontFamily = FontFamily.SansSerif,
    headlineLarge = type(28, 34, FontWeight.SemiBold),
    headlineMedium = type(22, 28, FontWeight.SemiBold),
    headlineSmall = type(20, 25, FontWeight.SemiBold),
    titleLarge = type(20, 25, FontWeight.SemiBold),
    titleMedium = type(17, 22, FontWeight.SemiBold),
    titleSmall = type(15, 20, FontWeight.SemiBold),
    bodyLarge = type(16, 21),
    bodyMedium = type(15, 20),
    bodySmall = type(13, 18),
    labelLarge = type(15, 20, FontWeight.Medium),
    labelMedium = type(12, 16, FontWeight.SemiBold),
    labelSmall = type(11, 13, FontWeight.Medium),
)

@Composable
fun RiverPilotTheme(dark: Boolean = isSystemInDarkTheme(), content: @Composable () -> Unit) {
    val context = LocalContext.current
    val colors = remember(context, dark, LocalConfiguration.current) {
        val base = when {
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.S -> if (dark) dynamicDarkColorScheme(context) else dynamicLightColorScheme(context)
            dark -> darkColorScheme()
            else -> lightColorScheme()
        }
        val ink = if (dark) Color(0xFFEDECE6) else Color(0xFF252620)
        val page = if (dark) Color(0xFF151613) else Color(0xFFFAF9F5)
        val card = if (dark) Color(0xFF242521) else Color(0xFFF0EFEA)
        val muted = if (dark) Color(0xFFC7C8BB) else Color(0xFF51534A)
        base.copy(
            primary = ink, onPrimary = page, secondary = muted, onSecondary = page,
            secondaryContainer = if (dark) Color(0xFF45483F) else Color(0xFFDEE1D5),
            onSecondaryContainer = ink,
            primaryContainer = if (dark) Color(0xFF43473B) else Color(0xFFDFE4D3),
            onPrimaryContainer = ink, inversePrimary = page,
            background = page, onBackground = ink, surface = page, onSurface = ink,
            surfaceTint = ink, surfaceVariant = card, onSurfaceVariant = muted,
            inverseSurface = ink, inverseOnSurface = page,
            surfaceContainerLowest = if (dark) Color(0xFF10110F) else Color.White,
            surfaceContainerLow = if (dark) Color(0xFF1C1D1A) else Color(0xFFF6F5F0),
            surfaceContainer = card,
            surfaceContainerHigh = if (dark) Color(0xFF2B2C27) else Color(0xFFEAE9E3),
            surfaceContainerHighest = if (dark) Color(0xFF34352F) else Color(0xFFE2E2DA),
            outlineVariant = if (dark) Color(0xFF46483E) else Color(0xFFD6D7CC),
            tertiaryContainer = if (dark) Color(0xFF342A16) else Color(0xFFF6ECD6),
            onTertiaryContainer = if (dark) Color(0xFFF3DDA8) else Color(0xFF3A2600),
            errorContainer = if (dark) Color(0xFF331D18) else Color(0xFFF4E4DF),
            onErrorContainer = if (dark) Color(0xFFF7C9BD) else Color(0xFF4A1B12),
        )
    }
    MaterialExpressiveTheme(colorScheme = colors, typography = riverPilotTypography) {
        ProvideTextStyle(riverPilotTypography.bodyMedium, content)
    }
}

/** Dismisses the soft keyboard and clears text focus when the user starts scrolling a list. */
@Composable
internal fun rememberDismissKeyboardOnScroll(): NestedScrollConnection {
    val focus = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    return remember(focus, keyboard) {
        object : NestedScrollConnection {
            override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
                if (source == NestedScrollSource.UserInput && available.y != 0f) {
                    focus.clearFocus()
                    keyboard?.hide()
                }
                return Offset.Zero
            }
        }
    }
}

/** The inline search and message fields share a compact outline and keep their native IME actions. */
@Composable
internal fun RiverPilotTextField(
    value: String,
    onValueChange: (String) -> Unit,
    placeholder: String,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    maxLines: Int = 1,
    leadingIcon: (@Composable () -> Unit)? = null,
    trailingIcon: (@Composable () -> Unit)? = null,
    keyboardOptions: KeyboardOptions = KeyboardOptions.Default,
    filled: Boolean = false,
) {
    val interaction = remember { MutableInteractionSource() }
    val fill = MaterialTheme.colorScheme.onSurface.copy(alpha = 0.06f)
    val colors = if (filled) OutlinedTextFieldDefaults.colors(focusedContainerColor = fill, unfocusedContainerColor = fill,
        unfocusedBorderColor = Color.Transparent, focusedBorderColor = MaterialTheme.colorScheme.outline) else OutlinedTextFieldDefaults.colors()
    val style = if (filled) MaterialTheme.typography.titleMedium.copy(fontWeight = FontWeight.Normal) else MaterialTheme.typography.bodyMedium
    val singleLine = maxLines == 1
    BasicTextField(
        value = value,
        onValueChange = onValueChange,
        modifier = modifier.heightIn(min = RiverPilotMetrics.touchTarget).semantics { contentDescription = placeholder },
        enabled = enabled,
        textStyle = style.copy(color = if (enabled) colors.unfocusedTextColor else colors.disabledTextColor),
        singleLine = singleLine,
        maxLines = maxLines,
        keyboardOptions = keyboardOptions,
        interactionSource = interaction,
        cursorBrush = SolidColor(colors.cursorColor),
        decorationBox = { innerTextField ->
            OutlinedTextFieldDefaults.DecorationBox(
                value = value,
                innerTextField = innerTextField,
                enabled = enabled,
                singleLine = singleLine,
                visualTransformation = VisualTransformation.None,
                interactionSource = interaction,
                placeholder = { Text(placeholder, Modifier.clearAndSetSemantics {}, style = style) },
                leadingIcon = leadingIcon,
                trailingIcon = trailingIcon,
                colors = colors,
                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                container = {
                    OutlinedTextFieldDefaults.Container(
                        enabled, false, interaction, modifier = if (filled) Modifier.padding(vertical = 2.dp) else Modifier,
                        colors = colors, shape = MaterialTheme.shapes.extraLarge,
                    )
                },
            )
        },
    )
}

/** The few colors that carry meaning; everything else comes from the theme. */
object StatusColors {
    val waiting: Color @Composable get() = if (MaterialTheme.colorScheme.surface.luminance() < 0.5f) Color(0xFFEFC16B) else Color(0xFF865600)
    val running: Color @Composable get() = MaterialTheme.colorScheme.onSurface
    val unread: Color @Composable get() = if (MaterialTheme.colorScheme.surface.luminance() < 0.5f) Color(0xFF98C1FF) else Color(0xFF2B5CA0)
    val online = Color(0xFF16A34A)

    @Composable
    fun of(attention: Attention): Color =
        when (attention) {
            Attention.Waiting -> waiting
            Attention.Running -> running
            Attention.Unread -> unread
            Attention.Idle -> MaterialTheme.colorScheme.outlineVariant
        }

    // The ordering Mac supplies an index. Both mobile clients use the same hues for a project.
    private val warps = listOf(250, 155, 65, 305, 20, 200, 350, 110, 300, 280, 325, 350, 27, 10)
        .map { hue -> Color.hsv(hue.toFloat(), saturation = 0.42f, value = 0.62f) }

    fun warp(index: Int): Color = warps[(kotlin.math.abs(index.toLong()) % warps.size).toInt()]

}

/** A centered message for an empty or unavailable page. */
@Composable
fun Unavailable(
    title: String,
    modifier: Modifier = Modifier,
    description: String = "",
    action: @Composable () -> Unit = {},
) {
    Column(
        modifier = modifier.fillMaxSize().padding(32.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterVertically),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(title, style = MaterialTheme.typography.titleMedium, textAlign = TextAlign.Center)
        if (description.isNotEmpty()) {
            Text(
                description,
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                textAlign = TextAlign.Center,
            )
        }
        action()
    }
}

/**
 * What links in one thread's Markdown resolve against: the GitHub URL of its workspace, for a
 * bare `#N`, what a `thread:<id>` link opens, and where its pictures are read from.
 */
data class MarkdownLinks(
    val repository: String? = null,
    val openThread: ((String) -> Unit)? = null,
    val pictures: PictureSource? = null,
)

val LocalMarkdownLinks = staticCompositionLocalOf { MarkdownLinks() }

/** Resolves the links in `content`'s Markdown against the thread `key`, on its host. */
@Composable
fun ThreadLinks(
    model: AppModel,
    key: ThreadKey,
    content: @Composable () -> Unit,
) {
    // A relative path in a reply starts in the thread's folder, as it does on the desktop. The
    // folder is the one the computer sent: a thread it sent only a title for has none here.
    val initial =
        remember(model, key) {
            val host = model.store.host(key.host)
            host?.repoUrls?.get(key.thread) to host?.takeIf { it.hasRow(key.thread) }?.thread(key.thread)?.cwd
        }
    val linkContext by remember(model, key) { model.store.observeLinkContext(key) }.collectAsStateWithLifecycle(initial)
    val (repository, cwd) = linkContext
    // A mention may name a thread on another host; find its owner when it is tapped.
    val links =
        remember(model, key, repository, cwd) {
            MarkdownLinks(repository, { id -> model.open(ThreadKey(model.store.hosts.value.owner(id, key.host), id)) }, PictureSource(model.store, key.host, cwd))
        }
    CompositionLocalProvider(LocalMarkdownLinks provides links, content = content)
}

@Composable
fun MarkdownView(
    text: String,
    modifier: Modifier = Modifier,
    bodyStyle: TextStyle = MaterialTheme.typography.bodyMedium,
) {
    val links = LocalMarkdownLinks.current
    val blocks = remember(text, links.repository) { MarkdownParser.blocks(text, links.repository) }
    ProvideTextStyle(bodyStyle) {
        Column(modifier, verticalArrangement = Arrangement.spacedBy(8.dp)) {
            for (block in blocks) MarkdownBlockView(block)
        }
    }
}

@Composable
private fun MarkdownBlockView(block: MarkdownBlock) {
    when (block) {
        is MarkdownBlock.Paragraph -> {
            val source = LocalMarkdownLinks.current.pictures
            val drawn = remember(block, source) { if (source == null) emptyList() else MarkdownParser.pictures(block.inline).filterNot { it.isRemote } }
            if (drawn.isEmpty()) {
                InlineText(block.inline)
            } else {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    InlineText(block.inline, picturesDrawn = true)
                    for (picture in drawn) {
                        val from = checkNotNull(source)
                        if (from.reads(picture.destination)) {
                            HostPicture(from, picture.destination, picture.description)
                        } else {
                            // Its description stands for it, as where pictures are not drawn.
                            Text(picture.label, Modifier.testTag("picture-unread"), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                    }
                }
            }
        }
        is MarkdownBlock.Heading ->
            InlineText(
                block.inline,
                when {
                    block.level <= 1 -> MaterialTheme.typography.titleLarge
                    block.level == 2 -> MaterialTheme.typography.titleMedium
                    else -> MaterialTheme.typography.titleSmall
                }.copy(fontWeight = FontWeight.Bold),
            )
        is MarkdownBlock.Code -> {
            val context = LocalContext.current
            var copied by remember(block.text) { mutableStateOf(false) }
            LaunchedEffect(copied) {
                if (copied) {
                    delay(1_500)
                    copied = false
                }
            }
            Column(
                Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(MaterialTheme.colorScheme.surfaceContainerHighest),
            ) {
                DisableSelection {
                    Row(
                        Modifier.fillMaxWidth().padding(start = 10.dp, end = 4.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            block.language.orEmpty(),
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        TextButton(
                            onClick = {
                                runCatching {
                                    context.getSystemService(ClipboardManager::class.java)
                                        .setPrimaryClip(ClipData.newPlainText(block.language ?: "code", block.text))
                                    copied = true
                                }
                            },
                            contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                            modifier = Modifier.heightIn(min = 32.dp),
                        ) {
                            Text(
                                stringResource(if (copied) R.string.message_code_copied else R.string.message_code_copy),
                                style = MaterialTheme.typography.labelSmall,
                            )
                        }
                    }
                }
                Box(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState())) {
                    Text(
                        block.text,
                        Modifier.padding(start = 10.dp, end = 10.dp, bottom = 10.dp),
                        style = MaterialTheme.typography.bodySmall,
                        fontFamily = FontFamily.Monospace,
                    )
                }
            }
        }
        is MarkdownBlock.Quote ->
            Row(Modifier.height(IntrinsicSize.Min), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Box(Modifier.width(3.dp).fillMaxHeight().background(MaterialTheme.colorScheme.outlineVariant))
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) { for (inner in block.blocks) MarkdownBlockView(inner) }
            }
        is MarkdownBlock.Listing ->
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                block.items.forEachIndexed { index, item ->
                    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(
                            if (block.ordered) "${index + 1}." else "•",
                            Modifier.widthIn(min = 16.dp),
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            textAlign = TextAlign.End,
                        )
                        Column(verticalArrangement = Arrangement.spacedBy(4.dp)) { for (inner in item) MarkdownBlockView(inner) }
                    }
                }
            }
        is MarkdownBlock.Table ->
            Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                // One column of cells per table column keeps the cells of a column the same width.
                block.header.forEachIndexed { column, heading ->
                    Column(Modifier.width(IntrinsicSize.Max), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        InlineText(heading, MaterialTheme.typography.bodySmall.copy(fontWeight = FontWeight.Bold))
                        HorizontalDivider()
                        for (row in block.rows) InlineText(row.getOrNull(column).orEmpty(), MaterialTheme.typography.bodySmall)
                    }
                }
            }
        MarkdownBlock.Rule -> HorizontalDivider(Modifier.fillMaxWidth())
    }
}

/**
 * `inline` as text. A picture on the web is a link to it. One on the host is its description,
 * unless `picturesDrawn`: the caller draws it under the text, and a paragraph that holds nothing
 * else shows no text at all.
 */
@Composable
private fun InlineText(
    inline: List<Inline>,
    style: TextStyle = LocalTextStyle.current,
    picturesDrawn: Boolean = false,
) {
    val link = TextLinkStyles(SpanStyle(color = MaterialTheme.colorScheme.primary, textDecoration = TextDecoration.Underline))
    val code = SpanStyle(fontFamily = FontFamily.Monospace, background = MaterialTheme.colorScheme.surfaceContainerHighest)
    val openThread = LocalMarkdownLinks.current.openThread
    val text =
        remember(inline, link, code, openThread, picturesDrawn) {
            buildAnnotatedString { append(inline, InlineStyles(link, code, openThread, picturesDrawn)) }
        }
    if (picturesDrawn && text.isBlank()) return
    Text(text, style = style)
}

private val previewLineMarkers = Regex("""^(?:(?:[-*+>]|#{1,6}|\d+\.)\s+)+""")

@Composable
internal fun HistoryPreview(text: String) {
    val colors = MaterialTheme.colorScheme
    val code = SpanStyle(fontFamily = FontFamily.Monospace)
    val preview = remember(text) {
        val summary = text.lineSequence().map { it.trim().replaceFirst(previewLineMarkers, "") }.filter { it.isNotEmpty() }.joinToString(" ").take(512)
        val block = MarkdownParser.blocks(summary).firstOrNull()
        val inline = when (block) {
            is MarkdownBlock.Paragraph -> block.inline
            is MarkdownBlock.Heading -> block.inline
            else -> listOf(Inline.Plain(summary))
        }
        buildAnnotatedString { append(inline, InlineStyles(null, code, null)) }
    }
    Text(preview, style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant, maxLines = 2,
        overflow = androidx.compose.ui.text.style.TextOverflow.Ellipsis)
}

private class InlineStyles(
    val link: TextLinkStyles?,
    val code: SpanStyle,
    val openThread: ((String) -> Unit)?,
    /** The caller draws the host's pictures under the text; a preview shows their descriptions. */
    val picturesDrawn: Boolean = false,
)

private fun AnnotatedString.Builder.append(
    inline: List<Inline>,
    styles: InlineStyles,
) {
    for (part in inline) {
        when (part) {
            is Inline.Plain -> append(part.text)
            is Inline.CodeSpan -> withStyle(styles.code) { append(part.text) }
            is Inline.Emphasized -> withStyle(SpanStyle(fontStyle = FontStyle.Italic)) { append(part.children, styles) }
            is Inline.Strong -> withStyle(SpanStyle(fontWeight = FontWeight.Bold)) { append(part.children, styles) }
            is Inline.Struck -> withStyle(SpanStyle(textDecoration = TextDecoration.LineThrough)) { append(part.children, styles) }
            is Inline.Linked -> {
                val thread = MarkdownParser.threadReference(part.destination)
                val annotation =
                    when {
                        styles.link == null -> null
                        part.destination.startsWith("https://") || part.destination.startsWith("http://") ->
                            LinkAnnotation.Url(part.destination, styles.link)
                        thread != null && styles.openThread != null ->
                            LinkAnnotation.Clickable(part.destination, styles.link) { styles.openThread.invoke(thread) }
                        // A file path or another scheme in a transcript stays text.
                        else -> null
                    }
                if (annotation != null) withLink(annotation) { append(part.children, styles) } else append(part.children, styles)
            }
            is Inline.Picture ->
                when {
                    part.isRemote -> withLink(LinkAnnotation.Url(part.destination, styles.link)) { append(part.label) }
                    !styles.picturesDrawn -> append(part.label)
                }
        }
    }
}
