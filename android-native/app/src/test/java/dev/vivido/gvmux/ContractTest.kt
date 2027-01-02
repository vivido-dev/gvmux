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
        val rows = targets(fixture("directory"), "pin")
        assertEquals(listOf("pin/first/1/1", "pin/second/1/1"), rows.map { it.identity })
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
    fun input() {
        val accepted = fixture("input").getJSONArray("accepted").objects()
        val target = targets(fixture("directory"), "pin").first()
        fun check(command: JSONObject) {
            val example = accepted.first { it.getString("op") == command.getString("op") }
            for (key in example.keys()) {
                assertEquals(key, example[key].toString(), command[key].toString())
            }
        }
        check(target.command("typing").put("text", "echo 你好"))
        check(target.command("key").put("key", "c").put("modifiers", org.json.JSONArray(listOf("Ctrl"))))
        val chat = fixture("chat")
        check(
            target
                .command("prompt")
                .put("identity", chat.getString("identity"))
                .put("status", chat.getString("status"))
                .put("text", "Go on")
        )
    }

    @Test
    fun invitation() {
        val data = JSONObject().put("pin", "a".repeat(64)).put("code", "a".repeat(64))
        fun check(host: String) = Host.invitation(data.put("host", host).toString())
        check("192.168.1.10:8080")
        assertThrows(IllegalArgumentException::class.java) { check("127.0.0.1:123@evil.com") }
    }

    private val studio = Host("192.168.1.8:8844", "a", "one", "studio")
    private val laptop = Host("192.168.1.9:8844", "b", "two", "laptop")

    @Test
    fun computersWithEqualNumbersStayApart() {
        val computers = Computers(listOf(studio, laptop))
        val (first, second) = computers.all
        computers.receive(fixture("directory"), first)
        computers.receive(fixture("directory"), second)
        assertEquals(4, computers.all.flatMap { it.targets!! }.map { it.identity }.toSet().size)
        computers.selected = "b/first/1/1"
        assertSame(second, computers.current!!.first)
        assertEquals("laptop  /  api", computers.place("api", "b"))

        // Nothing that happens to one computer closes a pane of the other.
        computers.receive(JSONObject().put("sessions", org.json.JSONArray()), first)
        assertEquals("b/first/1/1", computers.selected)
        computers.receive(JSONObject("{\"sessions\":[{}]}"), first)
        computers.receive(null, first)
        assertNull(first.targets)
        assertSame(second, computers.current!!.first)

        // A lost connection keeps the choice, and the end of the pane does not.
        computers.receive(null, second)
        assertNull(computers.current)
        computers.receive(fixture("directory"), second)
        assertSame(second, computers.current!!.first)
        computers.receive(JSONObject().put("sessions", org.json.JSONArray()), second)
        assertNull(computers.selected)
    }

    @Test
    fun changingTheListKeepsOtherComputers() {
        val computers = Computers(listOf(studio, laptop))
        val (first, second) = computers.all
        val changed =
            JSONObject(fixture("directory").toString().replace("\"blocked\"", "\"done\""))
        for (computer in computers.all) {
            computers.receive(fixture("directory"), computer)
            computers.receive(changed, computer)
        }
        assertEquals(listOf("b", "a"), computers.activity.map { it.computer })
        computers.selected = "a/first/1/1"

        computers.follow(listOf(studio.named("desk"), laptop))
        assertSame(first, computers.all[0])
        assertEquals("desk", first.name)
        computers.follow(listOf(laptop))
        assertSame(second, computers.all.single())
        assertNotNull(second.targets)
        assertNull(computers.selected)
        assertEquals(listOf("b"), computers.activity.map { it.computer })
        assertEquals("api", computers.place("api", "b"))
    }

    @Test
    fun hostList() {
        val old = Host(studio.host, "a", "old")
        assertEquals(mapOf("a" to studio.host), Host.labels(listOf(old)))
        val hosts = Host.adding(studio, Host.adding(laptop, listOf(old)))
        assertEquals(listOf("a", "b"), hosts.map { it.pin })
        assertEquals("one", hosts[0].token)
        assertEquals("studio", hosts[0].name)
        assertEquals("desk", Host.adding(studio, listOf(studio.named(" desk "))).single().name)
        assertEquals(
            mapOf("a" to "laptop (${studio.host})", "b" to "laptop (${laptop.host})"),
            Host.labels(listOf(studio.named("laptop"), laptop)),
        )
        assertEquals(64, studio.named("x".repeat(99)).name.length)
    }
}
