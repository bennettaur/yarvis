package dev.yarvis.android.ui.chat

import dev.yarvis.android.api.ToolActivity
import java.time.Duration
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.DateTimeParseException

/** What the waiting line under a running turn says. [seconds] counts from the tool call when one runs. */
fun waitingLabel(runningTool: String?, hasText: Boolean, seconds: Long): String = when {
    runningTool != null -> "Running $runningTool… ${seconds}s"
    hasText -> "Writing… ${seconds}s"
    else -> "Thinking… ${seconds}s"
}

/**
 * True when the list's last item ends within [slack] pixels of the viewport's
 * end, or there's nothing to scroll. A long last item whose top is all that shows is not near.
 */
fun isNearBottom(itemCount: Int, lastVisibleIndex: Int, lastItemEnd: Int, viewportEnd: Int, slack: Int): Boolean =
    itemCount == 0 || (lastVisibleIndex >= itemCount - 1 && lastItemEnd - viewportEnd <= slack)

/**
 * Whether new content moves the list straight to its end, rather than animating
 * to the top of its last item. A streaming reply jumps because an animation per
 * chunk would stutter. A turn that ends takes its waiting line with it, which
 * leaves the last visible index at or past the last item. That jumps too, or
 * the list would go back to the first line of the reply being read.
 */
fun jumpsToEnd(streaming: Boolean, itemCount: Int, lastVisibleIndex: Int): Boolean =
    streaming || lastVisibleIndex >= itemCount - 1

/**
 * Whether a chat has had no activity for two weeks, which the list folds under "Older".
 * A time that can't be read counts as recent.
 */
fun isOlderChat(updatedAt: String, now: Instant): Boolean = try {
    Duration.between(Instant.parse(updatedAt), now) >= Duration.ofDays(14)
} catch (_: DateTimeParseException) {
    false
}

private val dateFormat = DateTimeFormatter.ofPattern("d MMM")

/** A chat's last activity as the list shows it: "just now", "5 min ago", "3 h ago", "yesterday", then a date. */
fun relativeTime(iso: String, now: Instant, zone: ZoneId = ZoneId.systemDefault()): String {
    val then = try {
        Instant.parse(iso)
    } catch (_: DateTimeParseException) {
        return iso.take(16).replace('T', ' ')
    }
    val ago = Duration.between(then, now)
    return when {
        ago.toMinutes() < 1 -> "just now"
        ago.toMinutes() < 60 -> "${ago.toMinutes()} min ago"
        ago.toHours() < 24 -> "${ago.toHours()} h ago"
        ago.toDays() < 2 -> "yesterday"
        ago.toDays() < 7 -> "${ago.toDays()} days ago"
        else -> dateFormat.format(then.atZone(zone))
    }
}

/**
 * What the decision model flagged on a page this call read, or null. The server writes the verdict first, so
 * it survives the cut a stored result gets. An MCP server's tool may share the name, so only the built-in one counts.
 */
fun pageFlag(call: ToolActivity): String? {
    if (call.name != "read_web_page" || call.server != null || call.status != "ok") return null
    val result = call.result ?: return null
    return when {
        result.startsWith("{\"check\":\"injection\"") -> "Possible prompt injection"
        result.startsWith("{\"check\":\"malicious\"") -> "Possibly malicious page"
        else -> null
    }
}
