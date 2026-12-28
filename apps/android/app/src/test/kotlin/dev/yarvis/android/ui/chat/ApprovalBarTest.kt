package dev.yarvis.android.ui.chat

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ApprovalBarTest {
    @Test
    fun `a call is out of sight until one whole line of it shows`() {
        assertTrue(isOutOfSight(hidden = 300, visible = 0, line = 48))
        assertTrue(isOutOfSight(hidden = 300, visible = 47, line = 48))
        assertFalse(isOutOfSight(hidden = 300, visible = 48, line = 48))
    }

    @Test
    fun `a call that fits is in sight, however short it is`() {
        assertFalse(isOutOfSight(hidden = 0, visible = 0, line = 48))
        assertFalse(isOutOfSight(hidden = 0, visible = 20, line = 48))
    }
}
