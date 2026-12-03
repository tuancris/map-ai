package ai.mapai.mobile.ui

import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import org.junit.Assert.assertEquals
import org.junit.Test

class MarkdownTest {

    @Test
    fun parsesTheBlocksAgentsUse() {
        val blocks = parseBlocks(
            """
            ## Kết quả

            Đoạn **một**
            tiếp tục.

            | Mục | Giá trị |
            |---|---|
            | a | 1 |
            | b \| c | 2 |

            - một
              nối dòng
            - hai
              1. con

            ```rust
            fn main() {}
            ```
            > trích dẫn
            ---
            """.trimIndent(),
        )
        assertEquals(Block.Heading(2, "Kết quả"), blocks[0])
        assertEquals(Block.Paragraph("Đoạn **một**\ntiếp tục."), blocks[1])
        assertEquals(Block.Table(listOf("Mục", "Giá trị"), listOf(listOf("a", "1"), listOf("b | c", "2"))), blocks[2])
        val list = blocks[3] as Block.ListItems
        assertEquals(Block.Item(0, "•", "một nối dòng"), list.items[0])
        assertEquals(Block.Item(1, "1.", "con"), list.items[2])
        assertEquals(Block.Code("fn main() {}"), blocks[4])
        assertEquals(Block.Quote("trích dẫn"), blocks[5])
        assertEquals(Block.Rule, blocks[6])
    }

    @Test
    fun unfinishedCodeFenceWhileStreamingStaysCode() {
        assertEquals(listOf(Block.Code("let x = 1;")), parseBlocks("```\nlet x = 1;"))
    }

    @Test
    fun onlyWebLinksAreTappable() {
        val styles = InlineStyles(code = SpanStyle(), link = SpanStyle())
        val text = inline("Xem [docs](https://example.com) và [app.rs](src/remote/app.rs)", styles)
        val links = text.getLinkAnnotations(0, text.length).map { (it.item as LinkAnnotation.Url).url }
        assertEquals(listOf("https://example.com"), links)
        assertEquals("Xem docs và  app.rs ", text.text)
    }
}
