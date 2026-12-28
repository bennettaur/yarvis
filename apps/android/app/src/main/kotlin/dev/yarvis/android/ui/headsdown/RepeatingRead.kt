package dev.yarvis.android.ui.headsdown

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/**
 * Runs one [read] at a time, so an older answer can't land after a newer one.
 * A request made while one runs reads once more after it.
 */
internal class RepeatingRead(private val scope: CoroutineScope, private val read: suspend () -> Unit) {
    private var running: Job? = null
    private var again = false

    fun request() {
        if (running?.isActive == true) {
            again = true
            return
        }
        running = scope.launch {
            do {
                again = false
                read()
            } while (again)
        }
    }
}
