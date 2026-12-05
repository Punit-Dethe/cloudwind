package dev.cloudwind.app.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.FromPcAction
import dev.cloudwind.app.HomeActions
import dev.cloudwind.app.PendingOutboxDownload
import dev.cloudwind.app.ReceivedEntry
import dev.cloudwind.app.UiState
import dev.cloudwind.app.formatBytes
import dev.cloudwind.core.Outbox

/** Compact "From your PC" list: pending >100 MB downloads and recent received items, with Download / Copy / Open / View. */
@Composable
fun FromPcCard(ui: UiState, a: HomeActions, maxRows: Int = 5) {
    val col = CwTheme.colors
    val now = if (ui.nowSecs > 0) ui.nowSecs else System.currentTimeMillis() / 1000
    val fromTitle = if (ui.pcName.isNotBlank()) "From ${ui.pcName}" else "From your PC"
    val fromFoot = if (ui.pcName.isNotBlank()) "Things you send from ${ui.pcName}'s shelf land in Downloads." else "Things you send from your PC's shelf land in Downloads."
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        SectionLabel(fromTitle)
        InsetCard {
            val pending = ui.pendingFromPc.take(maxRows)
            val rows = ui.fromPc.take((maxRows - pending.size).coerceAtLeast(0))
            if (pending.isEmpty() && rows.isEmpty()) {
                Text(
                    text = "Nothing yet",
                    fontSize = 16.sp,
                    color = col.ink2,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 16.dp),
                )
            }
            pending.forEachIndexed { idx, p ->
                if (idx > 0) Hairline()
                PendingDownloadRow(p, now, a)
            }
            rows.forEachIndexed { idx, e ->
                if (pending.isNotEmpty() || idx > 0) Hairline()
                FromPcRow(e, now, a)
            }
            if (!ui.notificationsOn) {
                Hairline()
                Row(
                    modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Text(
                        text = "Notifications are off, so new items only show up here.",
                        fontSize = 13.5.sp,
                        lineHeight = 18.sp,
                        color = col.amber,
                        modifier = Modifier.weight(1f),
                    )
                    TintedBluePill("Turn On", onClick = a.notificationSettings)
                }
            }
        }
        SectionFootnote(fromFoot)
    }
}

@Composable
private fun FromPcRow(e: ReceivedEntry, now: Long, a: HomeActions) {
    val col = CwTheme.colors
    val what = when (e.kind) {
        Outbox.FILE -> if (e.size > 0) "In Downloads · ${formatBytes(e.size)}" else "In Downloads"
        Outbox.LINK -> "Link"
        else -> "Text"
    }
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 58.dp)
            .padding(start = 16.dp, end = 12.dp, top = 8.dp, bottom = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Column(Modifier.weight(1f)) {
            Text(
                text = e.title.ifBlank { "(empty)" },
                fontSize = 16.sp,
                fontWeight = FontWeight.Normal,
                color = col.ink1,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = "$what · ${relativeTime((now - e.at).coerceAtLeast(0))}",
                fontSize = 13.sp,
                color = col.ink2,
                maxLines = 1,
            )
        }
        for (action in e.actions) {
            TintedBluePill(
                text = action.label,
                onClick = { if (action == FromPcAction.COPY) a.copyFromPc(e) else a.openFromPc(e) },
            )
        }
    }
}

@Composable
private fun PendingDownloadRow(p: PendingOutboxDownload, now: Long, a: HomeActions) {
    val col = CwTheme.colors
    val status = if (p.approved) "Downloading…" else "Tap to download"
    val meta = buildString {
        if (p.size > 0) append(formatBytes(p.size)).append(" · ")
        append(status)
        if (p.created > 0) append(" · ").append(relativeTime((now - p.created).coerceAtLeast(0)))
    }
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 58.dp)
            .padding(start = 16.dp, end = 12.dp, top = 8.dp, bottom = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Column(Modifier.weight(1f)) {
            Text(
                text = p.name.ifBlank { "From PC" },
                fontSize = 16.sp,
                fontWeight = FontWeight.Normal,
                color = col.ink1,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = meta,
                fontSize = 13.sp,
                color = col.ink2,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        TintedBluePill(
            text = if (p.approved) "Retry" else "Download",
            onClick = { a.downloadFromPc(p) },
        )
    }
}

private fun relativeTime(secs: Long): String = when {
        secs < 60 -> "just now"
        secs < 3600 -> "${secs / 60} min ago"
        secs < 86400 -> "${secs / 3600} h ago"
        else -> "${secs / 86400} day${if (secs / 86400 == 1L) "" else "s"} ago"
    }
