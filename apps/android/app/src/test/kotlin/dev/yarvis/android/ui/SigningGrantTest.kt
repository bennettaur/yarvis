package dev.yarvis.android.ui

import dev.yarvis.android.approval
import dev.yarvis.android.ui.approvals.SigningGrant
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class SigningGrantTest {
    @Test
    fun `offers only the durations the approval allows`() {
        assertEquals(listOf("1 hour", "4 hours", "8 hours"), SigningGrant.offered(approval("a").copy(maxAllowForSecs = 8 * 3600)).map { it.label })
        assertEquals(listOf("1 hour", "4 hours"), SigningGrant.offered(approval("a").copy(maxAllowForSecs = 4 * 3600)).map { it.label })
        assertEquals(emptyList<String>(), SigningGrant.offered(approval("a")).map { it.label })
        assertEquals(0, SigningGrant.maxMinutes(approval("a")))
    }

    @Test
    fun `accepts whole custom minutes up to the max`() {
        val a = approval("a").copy(maxAllowForSecs = 8 * 3600)
        assertEquals(480 * 60, SigningGrant.customSecs("480", a))
        assertEquals(1200, SigningGrant.customSecs(" 20 ", a))
        for (bad in listOf("", "0", "481", "-1", "2.5", "1e1", "abc", "99999999999")) {
            assertNull(bad, SigningGrant.customSecs(bad, a))
        }
    }
}
