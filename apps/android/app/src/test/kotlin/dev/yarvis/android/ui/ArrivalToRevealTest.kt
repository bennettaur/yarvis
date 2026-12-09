package dev.yarvis.android.ui

import dev.yarvis.android.ui.attention.arrivalToReveal
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ArrivalToRevealTest {
    @Test
    fun `the first load is what was already waiting`() {
        assertNull(arrivalToReveal(emptySet(), listOf("a", "b"), firstVisibleIndex = 0))
    }

    @Test
    fun `a row added at the top is revealed, even before the list has moved`() {
        assertEquals(0, arrivalToReveal(setOf("a", "b"), listOf("new", "a", "b"), firstVisibleIndex = 0))
        assertEquals(0, arrivalToReveal(setOf("a", "b"), listOf("new", "a", "b"), firstVisibleIndex = 1))
    }

    @Test
    fun `a row added above the scrolled-to position is revealed where it is`() {
        assertEquals(1, arrivalToReveal(setOf("a", "b", "c", "d"), listOf("a", "new", "b", "c", "d"), firstVisibleIndex = 3))
    }

    @Test
    fun `a row added below what's on screen, or a removal, scrolls nowhere`() {
        assertNull(arrivalToReveal(setOf("a", "b", "c"), listOf("a", "b", "c", "new"), firstVisibleIndex = 1))
        assertNull(arrivalToReveal(setOf("a", "b", "c"), listOf("a", "c"), firstVisibleIndex = 0))
    }
}
