package dev.yarvis.android.ui.approvals

import dev.yarvis.android.api.ServerApproval

/** A quick choice for how long an approval may cover later requests. */
data class GrantDuration(val secs: Int, val label: String)

/**
 * The same choices and rules as the web's approvals list. Keep the durations in
 * step with `GRANT_DURATIONS` in `src/components/ApprovalsList.tsx`; the server
 * caps them at `MAX_GRANT`.
 */
object SigningGrant {
    val durations = listOf(
        GrantDuration(60 * 60, "1 hour"),
        GrantDuration(4 * 60 * 60, "4 hours"),
        GrantDuration(8 * 60 * 60, "8 hours"),
    )

    /** The quick choices [approval] allows. */
    fun offered(approval: ServerApproval): List<GrantDuration> =
        durations.filter { it.secs <= (approval.maxAllowForSecs ?: 0) }

    /** The most minutes the custom field accepts; 0 when the approval covers only itself. */
    fun maxMinutes(approval: ServerApproval): Int = (approval.maxAllowForSecs ?: 0) / 60

    /** Typed minutes as seconds to send, or null unless they're a whole number from 1 to [maxMinutes]. */
    fun customSecs(typed: String, approval: ServerApproval): Int? {
        val trimmed = typed.trim()
        if (trimmed.isEmpty() || !trimmed.all { it in '0'..'9' }) return null
        val minutes = trimmed.toIntOrNull() ?: return null
        return if (minutes in 1..maxMinutes(approval)) minutes * 60 else null
    }
}
