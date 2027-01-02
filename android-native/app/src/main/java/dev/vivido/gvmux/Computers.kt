package dev.vivido.gvmux

import androidx.compose.runtime.*
import org.json.JSONObject

/** One paired computer and what it last reported. */
class Computer(val host: Host) {
    val id = host.pin
    val api = Connection(host)
    var name by mutableStateOf("")

    /** Missing while there is no connection. */
    var targets by mutableStateOf<List<Target>?>(null)
}

class Change(val computer: String, val title: String, val location: String)

/** All paired computers. Each has its own connection, so losing one leaves the others alone. */
class Computers(hosts: List<Host>) {
    var all by mutableStateOf(emptyList<Computer>())
        private set

    var selected by mutableStateOf<String?>(null)
    val activity = mutableStateListOf<Change>()

    init {
        follow(hosts)
    }

    /** Follows exactly these hosts. One that is already followed keeps its connection. */
    fun follow(hosts: List<Host>) {
        val labels = Host.labels(hosts)
        all =
            hosts.map { host ->
                val known =
                    all.find {
                        it.id == host.pin &&
                            it.host.host == host.host &&
                            it.host.token == host.token
                    }
                (known ?: Computer(host)).apply { name = labels.getValue(host.pin) }
            }
        activity.removeAll { change -> all.none { it.id == change.computer } }
        if (all.none { it.owns(selected) }) selected = null
    }

    private fun Computer.owns(identity: String?) = identity?.startsWith("$id/") == true

    fun receive(frame: JSONObject?, computer: Computer) {
        // A computer with an unknown format counts as unreachable, and only that one.
        val next = frame?.let { runCatching { targets(it, computer.id) }.getOrNull() }
        val previous = computer.targets
        if (previous != null && next != null) {
            next
                .filter { it.agent != null }
                .forEach { row ->
                    if (previous.find { it.identity == row.identity }?.status != row.status) {
                        activity.add(
                            0,
                            Change(computer.id, "${row.title} · ${row.status}", row.location),
                        )
                        if (activity.size > 100) activity.removeAt(100)
                    }
                }
        }
        if (computer.owns(selected) && next != null && next.none { it.identity == selected })
            selected = null
        computer.targets = next
    }

    /** The selected pane as it is now, and the computer to ask about it. */
    val current
        get() = all.firstNotNullOfOrNull { computer ->
            computer.targets?.find { it.identity == selected }?.let { computer to it }
        }

    /** Puts the computer in front of a location once there is more than one. */
    fun place(location: String, computer: String): String {
        val name = all.find { it.id == computer }?.name
        return if (all.size > 1 && name != null) "$name  /  $location" else location
    }
}
