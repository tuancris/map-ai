package ai.mapai.mobile.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * Small Markdown renderer for agent answers: headings, paragraphs, lists,
 * quotes, fenced code, tables, rules and inline bold/italic/code/links.
 * Parsing is cheap and keyed on the text, so streaming stays smooth.
 */
@Composable
fun Markdown(text: String, modifier: Modifier = Modifier) {
    val blocks = remember(text) { parseBlocks(text) }
    val p = MapAi.colors
    val styles = remember(p) {
        InlineStyles(
            code = SpanStyle(fontFamily = FontFamily.Monospace, background = p.codeBg, fontSize = 13.sp),
            link = SpanStyle(color = p.accent, textDecoration = TextDecoration.Underline),
        )
    }
    Column(modifier, verticalArrangement = Arrangement.spacedBy(8.dp)) {
        for (block in blocks) {
            when (block) {
                is Block.Heading -> Text(
                    inline(block.text, styles),
                    style = when (block.level) {
                        1 -> MaterialTheme.typography.titleLarge
                        2 -> MaterialTheme.typography.titleMedium.copy(fontSize = 17.sp)
                        else -> MaterialTheme.typography.titleMedium.copy(fontSize = 15.sp)
                    },
                    modifier = Modifier.padding(top = 4.dp),
                )
                is Block.Paragraph -> Text(inline(block.text, styles), style = MaterialTheme.typography.bodyLarge)
                is Block.Quote -> Row(Modifier.height(IntrinsicSize.Min)) {
                    Box(Modifier.width(3.dp).fillMaxHeight().background(p.border))
                    Text(
                        inline(block.text, styles),
                        style = MaterialTheme.typography.bodyLarge,
                        color = p.muted,
                        modifier = Modifier.padding(start = 10.dp),
                    )
                }
                is Block.ListItems -> Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    for (item in block.items) {
                        Row(Modifier.padding(start = (item.depth * 16).dp)) {
                            Text(
                                item.marker,
                                style = MaterialTheme.typography.bodyLarge,
                                color = p.muted,
                                modifier = Modifier.width(if (item.marker.length > 2) 28.dp else 18.dp),
                            )
                            Text(inline(item.text, styles), style = MaterialTheme.typography.bodyLarge)
                        }
                    }
                }
                is Block.Code -> CodeBlock(block.code)
                is Block.Table -> TableBlock(block, styles)
                Block.Rule -> HorizontalDivider(color = p.border)
            }
        }
    }
}

@Composable
fun CodeBlock(code: String) {
    val p = MapAi.colors
    Box(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(10.dp))
            .background(p.codeBg)
            .border(1.dp, p.border, RoundedCornerShape(10.dp)),
    ) {
        Text(
            code,
            style = Mono,
            color = p.ink,
            softWrap = false,
            modifier = Modifier
                .horizontalScroll(rememberScrollState())
                .padding(12.dp),
        )
    }
}

@Composable
private fun TableBlock(table: Block.Table, styles: InlineStyles) {
    val p = MapAi.colors
    val widths = remember(table) {
        table.header.indices.map { column ->
            val longest = (listOf(table.header) + table.rows).maxOf { it.getOrNull(column)?.length ?: 0 }
            (longest * 7.6f + 20f).coerceIn(64f, 260f).dp
        }
    }
    Box(
        Modifier
            .clip(RoundedCornerShape(10.dp))
            .border(1.dp, p.border, RoundedCornerShape(10.dp))
            .horizontalScroll(rememberScrollState()),
    ) {
        Column {
            (listOf(table.header) + table.rows).forEachIndexed { index, row ->
                if (index > 0) HorizontalDivider(color = p.border)
                Row(
                    Modifier.background(if (index == 0) p.side else p.canvas),
                    verticalAlignment = Alignment.Top,
                ) {
                    widths.forEachIndexed { column, width ->
                        Text(
                            inline(row.getOrElse(column) { "" }, styles),
                            style = MaterialTheme.typography.bodyMedium.copy(
                                fontWeight = if (index == 0) FontWeight.SemiBold else FontWeight.Normal,
                            ),
                            modifier = Modifier.width(width).padding(horizontal = 10.dp, vertical = 8.dp),
                        )
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------- parsing

@Immutable
sealed interface Block {
    data class Heading(val level: Int, val text: String) : Block
    data class Paragraph(val text: String) : Block
    data class Quote(val text: String) : Block
    data class ListItems(val items: List<Item>) : Block
    data class Code(val code: String) : Block
    data class Table(val header: List<String>, val rows: List<List<String>>) : Block
    data object Rule : Block

    data class Item(val depth: Int, val marker: String, val text: String)
}

private val headingRe = Regex("^(#{1,6})\\s+(.*)$")
private val bulletRe = Regex("^(\\s*)([-*+]|\\d{1,3}[.)])\\s+(.*)$")
private val ruleRe = Regex("^\\s*([-*_])(\\s*\\1){2,}\\s*$")
private val tableSepRe = Regex("^\\s*\\|?\\s*:?-{2,}:?\\s*(\\|\\s*:?-{2,}:?\\s*)*\\|?\\s*$")

fun parseBlocks(text: String): List<Block> {
    val lines = text.replace("\r\n", "\n").split('\n')
    val blocks = mutableListOf<Block>()
    val paragraph = StringBuilder()
    fun flush() {
        if (paragraph.isNotBlank()) blocks += Block.Paragraph(paragraph.toString().trim())
        paragraph.clear()
    }
    var i = 0
    while (i < lines.size) {
        val line = lines[i]
        val trimmed = line.trimStart()
        when {
            trimmed.startsWith("```") || trimmed.startsWith("~~~") -> {
                flush()
                val fence = trimmed.take(3)
                val code = StringBuilder()
                i++
                while (i < lines.size && !lines[i].trimStart().startsWith(fence)) {
                    if (code.isNotEmpty()) code.append('\n')
                    code.append(lines[i])
                    i++
                }
                blocks += Block.Code(code.toString())
            }
            line.isBlank() -> flush()
            headingRe.matches(trimmed) -> {
                flush()
                val match = headingRe.find(trimmed)!!
                blocks += Block.Heading(match.groupValues[1].length, match.groupValues[2].trimEnd('#', ' '))
            }
            ruleRe.matches(line) -> { flush(); blocks += Block.Rule }
            trimmed.startsWith("|") && i + 1 < lines.size && tableSepRe.matches(lines[i + 1]) -> {
                flush()
                val header = cells(trimmed)
                val rows = mutableListOf<List<String>>()
                i += 2
                while (i < lines.size && lines[i].trimStart().startsWith("|")) {
                    rows += cells(lines[i].trim())
                    i++
                }
                blocks += Block.Table(header, rows)
                continue
            }
            trimmed.startsWith(">") -> {
                flush()
                val quote = StringBuilder()
                while (i < lines.size && lines[i].trimStart().startsWith(">")) {
                    if (quote.isNotEmpty()) quote.append('\n')
                    quote.append(lines[i].trimStart().removePrefix(">").trimStart())
                    i++
                }
                blocks += Block.Quote(quote.toString())
                continue
            }
            bulletRe.matches(line) -> {
                flush()
                val items = mutableListOf<Block.Item>()
                while (i < lines.size) {
                    val match = bulletRe.find(lines[i])
                    if (match != null) {
                        val marker = match.groupValues[2].let { if (it[0].isDigit()) it else "•" }
                        items += Block.Item(match.groupValues[1].length / 2, marker, match.groupValues[3])
                    } else if (lines[i].isNotBlank() && lines[i].startsWith("  ") && items.isNotEmpty()) {
                        val last = items.removeAt(items.lastIndex)
                        items += last.copy(text = last.text + " " + lines[i].trim())
                    } else {
                        break
                    }
                    i++
                }
                blocks += Block.ListItems(items)
                continue
            }
            else -> {
                if (paragraph.isNotEmpty()) paragraph.append('\n')
                paragraph.append(line.trim())
            }
        }
        i++
    }
    flush()
    return blocks
}

private fun cells(row: String): List<String> =
    row.trim().removePrefix("|").removeSuffix("|").split(Regex("(?<!\\\\)\\|")).map { it.trim().replace("\\|", "|") }

// ---------------------------------------------------------------- inline

@Immutable
data class InlineStyles(val code: SpanStyle, val link: SpanStyle)

private val WEB_LINK = Regex("^https?://[^\\s]+$", RegexOption.IGNORE_CASE)

private val inlineRe = Regex(
    "`([^`]+)`" +                              // 1 code
        "|\\*\\*(.+?)\\*\\*|__(.+?)__" +       // 2,3 bold
        "|~~(.+?)~~" +                          // 4 strike
        "|\\[([^\\]]+)]\\(([^)\\s]+)\\)" +       // 5,6 link
        "|(?<![\\w*])\\*(?!\\s)(.+?)(?<!\\s)\\*(?!\\*)" + // 7 italic
        "|(?<!\\w)_(?!\\s)(.+?)(?<!\\s)_(?!\\w)",       // 8 italic
)

fun inline(text: String, styles: InlineStyles): AnnotatedString = buildAnnotatedString { appendInline(text, styles) }

private fun AnnotatedString.Builder.appendInline(text: String, styles: InlineStyles) {
    var cursor = 0
    for (match in inlineRe.findAll(text)) {
        append(text.substring(cursor, match.range.first))
        val g = match.groupValues
        when {
            g[1].isNotEmpty() -> withStyle(styles.code) { append(" ${g[1]} ") }
            g[2].isNotEmpty() || g[3].isNotEmpty() ->
                withStyle(SpanStyle(fontWeight = FontWeight.SemiBold)) { appendInline(g[2].ifEmpty { g[3] }, styles) }
            g[4].isNotEmpty() ->
                withStyle(SpanStyle(textDecoration = TextDecoration.LineThrough)) { appendInline(g[4], styles) }
            // Agents also link local files (`[app.rs](src/app.rs)`); the phone
            // has nothing to open those with, so only web links are tappable.
            g[5].isNotEmpty() && WEB_LINK.matches(g[6]) ->
                withLink(LinkAnnotation.Url(g[6], TextLinkStyles(styles.link))) { append(g[5]) }
            g[5].isNotEmpty() -> withStyle(styles.code) { append(" ${g[5]} ") }
            else -> withStyle(SpanStyle(fontStyle = FontStyle.Italic)) { appendInline(g[7].ifEmpty { g[8] }, styles) }
        }
        cursor = match.range.last + 1
    }
    append(text.substring(cursor))
}
