package dev.vivido.gvmux

import androidx.compose.ui.text.AnnotatedString
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class ContractTest {
    private fun fixture(name: String) =
        JSONObject(
            javaClass.getResourceAsStream("/$name.json")!!.bufferedReader().use { it.readText() }
        )

    @Test
    fun identity() {
        val rows = targets(fixture("directory"))
        assertEquals(listOf("first/1/1", "second/1/1"), rows.map { it.identity })
        assertEquals(8L, rows[1].command("key").getLong("revision"))
        assertEquals("blocked", rows.first().status)
    }

    @Test
    fun grid() {
        val frame = fixture("grid")
        val lines = mutableMapOf<Int, AnnotatedString>()
        render(frame, lines)
        assertEquals("你好 ", lines[0]?.text)
        frame.put("full", false).getJSONArray("rows").remove(0)
        render(frame, lines)
        assertEquals("你好 ", lines[0]?.text)
    }

    @Test
    fun invitation() {
        val data = JSONObject().put("pin", "a".repeat(64)).put("code", "a".repeat(64))
        fun check(host: String) = Host.invitation(data.put("host", host).toString())
        check("192.168.1.10:8080")
        assertThrows(IllegalArgumentException::class.java) { check("127.0.0.1:123@evil.com") }
    }
}
