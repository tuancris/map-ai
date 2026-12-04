package ai.mapai.mobile.data

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** Messages below are copied from what the desktop bridge actually sends. */
class ProtocolTest {

    private fun decode(json: String) = ProtocolJson.decodeFromString<Incoming>(json)

    @Test
    fun decodesEveryDesktopMessage() {
        assertEquals(Incoming.Hello(1, "CRIS"), decode("""{"type":"hello","version":1,"computer":"CRIS"}"""))
        val chats = decode(
            """{"type":"chats","chats":[{"id":2,"title":"Chỉ trả lời","agent":"Claude","folder":null,""" +
                """"pinned":false,"running":true,"blocked":false,"queued":0,"turns":1}],"notice":null}""",
        ) as Incoming.Chats
        assertTrue(chats.chats.single().running)
        val chat = decode(
            """{"type":"chat","chat":{"id":2,"title":"t","agent":"Claude","folder":"Map AI","running":true,""" +
                """"blocked":false,"queued":["sau"],"first":0,"turns":[{"prompt":"hi","answer":"","tools":[],""" +
                """"status":"Đang chạy","images":0,"files":[]}]}}""",
        ) as Incoming.Chat
        assertEquals(listOf("sau"), chat.chat.queued)
        assertEquals(Incoming.Delta(2, 0, "OK"), decode("""{"type":"delta","chat":2,"turn":0,"text":"OK"}"""))
        assertEquals(Incoming.Created(5), decode("""{"type":"created","chat":5}"""))
        assertEquals(Incoming.Status(2, 0, null), decode("""{"type":"status","chat":2,"turn":0,"text":null}"""))
    }

    @Test
    fun workspacePreservesTheExactCommandAndSqlNulls() {
        val question = decode(
            """{"type":"job_question","job":8,"kind":"ssh","target":"test","command":"ls -la"}""",
        ) as Incoming.JobQuestion
        assertEquals("ls -la", question.command)
        assertEquals("""{"type":"approve_job","job":8,"allow":false}""", Commands.approveJob(8, false))
        val db = decode(
            """{"type":"db_result","job":9,"result":{"sets":[{"columns":["a"],"numeric":[false],"rows":[[null]],""" +
                """"affected":null,"command":"SELECT","more":false}],"notices":[],"elapsed_ms":1,"cut":false},"error":null}""",
        ) as Incoming.DbResult
        assertEquals(listOf(listOf<String?>(null)), db.result?.sets?.single()?.rows)
    }

    @Test
    fun streamingEventsUpdateOnlyTheirTurn() {
        val view = ChatView(id = 9, title = "t", agent = "Codex", first = 10, turns = listOf(Turn("a"), Turn("b")))
        val streamed = view
            .apply(Incoming.Delta(9, 11, "Xin "))
            .apply(Incoming.Delta(9, 11, "chào"))
            .apply(Incoming.Tool(9, 11, "Read main.rs"))
            .apply(Incoming.Delta(8, 11, "other chat"))
            .apply(Incoming.Delta(9, 3, "unloaded turn"))
        assertEquals("Xin chào", streamed.turns[1].answer)
        assertEquals(listOf("Read main.rs"), streamed.turns[1].tools)
        assertEquals("", streamed.turns[0].answer)
        assertEquals("Hết", streamed.apply(Incoming.Answer(9, 11, "Hết")).turns[1].answer)
    }

    @Test
    fun freshSnapshotKeepsOlderTurnsAlreadyLoaded() {
        val loaded = ChatView(9, "t", "Codex", first = 0, turns = List(40) { Turn("p$it") })
        val pushed = ChatView(9, "t", "Codex", first = 11, turns = List(30) { Turn("p${it + 11}", answer = "new") })
        val merged = pushed.merge(loaded)
        assertEquals(0, merged.first)
        assertEquals(41, merged.turns.size)
        assertEquals("p10", merged.turns[10].prompt)
        assertEquals("new", merged.turns[11].answer)
        assertEquals(pushed, pushed.merge(loaded.copy(id = 1)))
    }

    @Test
    fun commandsMatchDesktopNames() {
        assertEquals("""{"type":"send","chat":3,"text":"hi","images":["aGk="]}""", Commands.send(3, "hi", listOf("aGk=")))
        assertEquals("""{"type":"new_chat"}""", Commands.newChat(null))
        assertEquals("""{"type":"open","chat":3,"turns":30}""", Commands.open(3, 30))
    }
}
