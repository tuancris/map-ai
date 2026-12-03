package ai.mapai.mobile.data

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assume.assumeTrue
import org.junit.Test

/**
 * Talks to a real Map AI bridge. Skipped unless MAPAI_E2E_TOKEN is set:
 * run Map AI with MAPAI_REMOTE_BIND=127.0.0.1 and the phone remote enabled.
 */
class LiveBridgeTest {

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test
    fun createsChatSendsMessageAndStreamsAnswer() = runBlocking {
        val token = System.getenv("MAPAI_E2E_TOKEN")
        assumeTrue("MAPAI_E2E_TOKEN not set", !token.isNullOrBlank())
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default.limitedParallelism(1))
        val connection = Connection(scope) { System.nanoTime() / 1_000_000 }
        connection.connect(Pairing("127.0.0.1", 8765, token!!, "test"))
        withTimeout(10_000) { connection.phase.first { it == Phase.Online } }
        withTimeout(10_000) { connection.chats.first { it.isNotEmpty() } }
        println("computer=${connection.computer.value} chats=${connection.chats.value.map { it.title }}")

        val created = async { connection.created.first() }
        connection.newChat(like = connection.chats.value.first().id)
        val chat = withTimeout(10_000) { created.await() }
        connection.openChat(chat)
        withTimeout(10_000) { connection.open.first { it?.id == chat } }

        connection.sendMessage(chat, "Chỉ trả lời đúng một từ: OK", emptyList())
        withTimeout(30_000) { connection.open.first { it?.running == true } }
        val done = withTimeout(180_000) { connection.open.first { it?.running == false && it.turns.isNotEmpty() } }!!
        println("answer=${done.turns.last().answer} status=${done.turns.last().status}")
        assertEquals(null, done.turns.last().status)
        assertEquals("OK", done.turns.last().answer.trim().trimEnd('.'))
        connection.disconnect()
    }
}
