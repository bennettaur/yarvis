package dev.yarvis.android.ui.more

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.automirrored.filled.List
import androidx.compose.material.icons.filled.Create
import androidx.compose.material.icons.filled.DateRange
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.ListItem
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import dev.yarvis.android.MorePage
import dev.yarvis.android.title

/** The pages that don't have a tab of their own. */
@Composable
internal fun MoreScreen(pages: List<MorePage>, onOpen: (MorePage) -> Unit, modifier: Modifier = Modifier) {
    Column(modifier.fillMaxSize().verticalScroll(rememberScrollState())) {
        for (page in pages) {
            ListItem(
                headlineContent = { Text(title(page.route)) },
                leadingContent = { PageIcon(page) },
                modifier = Modifier.clickable { onOpen(page) },
            )
            HorizontalDivider()
        }
    }
}

@Composable
private fun PageIcon(page: MorePage) {
    val icon = when (page) {
        MorePage.Terminal -> Icons.AutoMirrored.Filled.KeyboardArrowRight
        MorePage.Tasks -> Icons.AutoMirrored.Filled.List
        MorePage.Artifacts -> Icons.Filled.Create
        MorePage.Automations -> Icons.Filled.DateRange
        MorePage.Factory -> Icons.Filled.PlayArrow
    }
    Icon(icon, contentDescription = null)
}
