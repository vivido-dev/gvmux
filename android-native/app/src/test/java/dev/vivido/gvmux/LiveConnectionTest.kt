package dev.vivido.gvmux

import java.io.File
import kotlinx.coroutines.*
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assume.assumeTrue
import org.junit.Test

/** Run through scripts/mobile-smoke.py --android on a disposable loopback host. */
class LiveConnectionTest {
    @Test
    fun authenticatedSessionStream() {
        val input = System.getenv("GVMUX_SMOKE_INPUT")
        assumeTrue(input != null)
        val info = JSONObject(File(input!!).readText())
        val api =
            Connection(Host(info.getString("host"), info.getString("pin"), info.getString("token")))
        val command = JSONObject().put("op", "sessions")
        runBlocking {
            withTimeout(12000) {
                assertEquals(2, targets(api.post(command), "pin").size)
                val received = CompletableDeferred<Int>()
                val feed = launch {
                    api.listen(command) { received.complete(it?.let { targets(it, "pin") }?.size ?: -1) }
                }
                try {
                    assertEquals(2, received.await())
                } finally {
                    feed.cancelAndJoin()
                }
            }
        }
    }
}
