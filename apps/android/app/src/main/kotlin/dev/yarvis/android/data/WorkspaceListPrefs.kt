package dev.yarvis.android.data

/** Whether the workspace list is grouped by factory run rather than by repo. */
interface WorkspaceListPrefs {
    suspend fun groupByRun(): Boolean
    suspend fun saveGroupByRun(byRun: Boolean)
}
