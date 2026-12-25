package dev.yarvis.android.ui.factory

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch

/**
 * Ends what this page is doing once [signingOut] turns true, and everything it
 * would start after. Its buttons stay on screen until the server has revoked
 * the device, and an answer can let an agent build or merge.
 */
fun ViewModel.stopOnSignOut(signingOut: Flow<Boolean>) {
    viewModelScope.launch {
        signingOut.first { it }
        viewModelScope.cancel()
    }
}
