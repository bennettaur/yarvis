package dev.yarvis.android.ui.headsdown

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import dev.yarvis.android.api.Scorecard

/** How heads-down mode has been doing over the last few weeks, loaded once opened. */
@Composable
internal fun WeeklyScorecard(scorecard: Scorecard?, error: String?, onOpen: () -> Unit) {
    Foldable("Week by week", key = "scorecard", onOpen = onOpen) {
        Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
            ErrorText(error)
            if (scorecard == null) {
                if (error == null) Note("Loading…")
                return@Column
            }
            val weeks = weekHeadings(scorecard.weeks)
            ScoreTable("Week of", weeks, scoreRows(scorecard))
            if (scorecard.tools.isNotEmpty()) ScoreTable("Approvals you denied", weeks, denialRows(scorecard.tools))
        }
    }
}

/** Scrolls sideways, since a phone has no room for every week. */
@Composable
private fun ScoreTable(title: String, weeks: List<String>, rows: List<ScoreRow>) {
    Column(Modifier.horizontalScroll(rememberScrollState())) {
        Row {
            Cell(title, LABEL_WIDTH, header = true)
            weeks.forEach { Cell(it, WEEK_WIDTH, header = true, align = TextAlign.End) }
        }
        for (row in rows) {
            Row(Modifier.padding(vertical = 4.dp)) {
                Column(Modifier.width(LABEL_WIDTH)) {
                    Cell(row.label, LABEL_WIDTH)
                    row.hint?.let { Text(it, style = MaterialTheme.typography.labelSmall, color = muted) }
                }
                row.values.forEach { Cell(it, WEEK_WIDTH, align = TextAlign.End) }
            }
        }
    }
}

@Composable
private fun Cell(text: String, width: Dp, header: Boolean = false, align: TextAlign = TextAlign.Start) = Text(
    text,
    style = MaterialTheme.typography.bodySmall,
    color = if (header) muted else MaterialTheme.colorScheme.onSurface,
    textAlign = align,
    modifier = Modifier.width(width),
)

private val LABEL_WIDTH = 168.dp
private val WEEK_WIDTH = 112.dp
