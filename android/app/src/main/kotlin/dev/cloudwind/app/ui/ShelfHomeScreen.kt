package dev.cloudwind.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.QuarantinedShelfOp
import dev.cloudwind.app.UiState
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfSync

sealed interface ClipsFilter {
    data object All : ClipsFilter
    data object Favorites : ClipsFilter
    data object FromPc : ClipsFilter
    data class Collection(val categoryId: String) : ClipsFilter
    data class Type(val kind: String) : ClipsFilter
}

/**
 * Clipboard-first Home screen:
 *  - "Cloudwind" title, Settings gear
 *  - Compact PC connection status row
 *  - All Clips / Favorites / From your PC
 *  - Collections (shared categories with color + count, New Collection)
 *  - Types (Text, Link, Image, File, Color, Code with counts)
 *  - Phone Backup (optional add-on entry)
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
fun ShelfHomeScreen(
    ui: UiState,
    onOpenClips: (ClipsFilter) -> Unit,
    onNewCollection: () -> Unit,
    onEditCollection: (ShelfCategory) -> Unit,
    onOpenSettings: () -> Unit,
    onOpenBackup: () -> Unit,
    onSyncNow: () -> Unit,
    onMoveQuarantined: (QuarantinedShelfOp) -> Unit = {},
    onQuickSendQuarantined: (QuarantinedShelfOp) -> Unit = {},
    onDeleteQuarantined: (QuarantinedShelfOp) -> Unit = {},
) {
    val col = CwTheme.colors
    val nowMs = if (ui.nowSecs > 0L) ui.nowSecs * 1000L else System.currentTimeMillis()
    val allCount = ui.shelfItems.size
    val favCount = ui.shelfItems.count { it.favorite }
    val fromPcCount = ui.fromPc.size + ui.pendingFromPc.size
    val countsByCat = ui.shelfItems.groupingBy { it.category }.eachCount()
    val countsByKind = ui.shelfItems.groupingBy { it.kind }.eachCount()

    val orderedTypes = listOf(
        ShelfSync.KIND_TEXT to "Text",
        ShelfSync.KIND_LINK to "Link",
        ShelfSync.KIND_IMAGE to "Image",
        ShelfSync.KIND_FILE to "File",
        ShelfSync.KIND_COLOR to "Color",
        ShelfSync.KIND_CODE to "Code",
    )

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(col.bgApp)
            .statusBarsPadding()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 16.dp)
            .navigationBarsPadding(),
        verticalArrangement = Arrangement.spacedBy(20.dp),
    ) {
        // ---- Top Header: "Cloudwind" + Settings ----
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = 12.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = "Cloudwind",
                fontSize = 32.sp,
                fontWeight = FontWeight.Bold,
                letterSpacing = (-1.0).sp,
                color = col.ink1,
            )
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Box(
                    modifier = Modifier
                        .size(36.dp)
                        .clip(CircleShape)
                        .background(col.pillBg)
                        .border(0.5.dp, col.cardBorder, CircleShape)
                        .springClickable(onClick = onOpenSettings),
                    contentAlignment = Alignment.Center,
                ) {
                    GearIcon(col.ink1, Modifier.size(18.dp))
                }
            }
        }

        // ---- Compact Connection Status Row ----
        ConnectionStatusPill(
            ui = ui,
            nowMs = nowMs,
            onSyncNow = onSyncNow,
        )

        // ---- Quarantined ("Not synced") Banner / List ----
        if (ui.quarantinedOps.isNotEmpty()) {
            NotSyncedBannerCard(
                ops = ui.quarantinedOps,
                hasCategories = ui.shelfCategories.isNotEmpty(),
                onMove = onMoveQuarantined,
                onQuickSend = onQuickSendQuarantined,
                onDelete = onDeleteQuarantined,
            )
        }

        // ---- Smart Lists: All Clips / Favorites / From your PC ----
        InsetCard {
            if (!ui.shelfUnsupported) {
                HomeListRow(
                    icon = { HistoryGridTabIcon(col.ink2, Modifier.size(19.dp)) },
                    label = "All Clips",
                    count = allCount,
                    onClick = { onOpenClips(ClipsFilter.All) },
                )
                Hairline(indent = 52.dp)
                HomeListRow(
                    icon = { StarIcon(col.amberSolid, filled = false, modifier = Modifier.size(19.dp)) },
                    label = "Favorites",
                    count = favCount,
                    onClick = { onOpenClips(ClipsFilter.Favorites) },
                )
                Hairline(indent = 52.dp)
            }
            HomeListRow(
                icon = { ReceiveTrayIcon(col.blue, Modifier.size(19.dp)) },
                label = if (ui.pcName.isNotBlank()) "From ${ui.pcName}" else "From your PC",
                count = fromPcCount,
                onClick = { onOpenClips(ClipsFilter.FromPc) },
            )
        }

        // ---- Collections (Shared Categories) ----
        if (ui.shelfUnsupported) {
            InsetCard {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        text = if (ui.pcName.isNotBlank()) "Update Cloudwind on ${ui.pcName}" else "Update Cloudwind on your PC",
                        fontSize = 15.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = col.ink1,
                    )
                    Text(
                        text = "Shared categories need a newer Cloudwind agent on your PC. From your PC and Backup still work.",
                        fontSize = 13.5.sp,
                        lineHeight = 19.sp,
                        color = col.ink2,
                    )
                }
            }
        } else {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    text = "Collections",
                    fontSize = 14.sp,
                    fontWeight = FontWeight.Medium,
                    color = col.ink2,
                    modifier = Modifier.padding(horizontal = 4.dp),
                )
                InsetCard {
                    if (ui.shelfCategories.isEmpty()) {
                        Text(
                            text = "No shared collections yet",
                            fontSize = 15.sp,
                            color = col.ink2,
                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 14.dp),
                        )
                    } else {
                        ui.shelfCategories.forEachIndexed { idx, cat ->
                            if (idx > 0) Hairline(indent = 52.dp)
                            val folderColor = parseHexColor(cat.color, col.blue)
                            val count = countsByCat[cat.id] ?: 0
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(52.dp)
                                    .combinedClickable(
                                        onClick = { onOpenClips(ClipsFilter.Collection(cat.id)) },
                                        onLongClick = { onEditCollection(cat) },
                                    )
                                    .padding(horizontal = 16.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(14.dp),
                            ) {
                                FolderFilledIcon(folderColor, Modifier.size(20.dp))
                                Text(
                                    text = cat.name,
                                    fontSize = 16.sp,
                                    fontWeight = FontWeight.Normal,
                                    color = col.ink1,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.weight(1f),
                                )
                                if (count > 0) {
                                    Text(
                                        text = count.toString(),
                                        fontSize = 15.sp,
                                        color = col.ink2,
                                    )
                                }
                                ChevronIcon(col.ink3, Modifier.size(12.dp))
                            }
                        }
                    }
                    Hairline(indent = 52.dp)
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(50.dp)
                            .clickable(onClick = onNewCollection)
                            .padding(horizontal = 16.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(14.dp),
                    ) {
                        Box(Modifier.size(20.dp), contentAlignment = Alignment.Center) {
                            PlusIcon(col.blue, Modifier.size(15.dp))
                        }
                        Text(
                            text = "New Collection",
                            fontSize = 15.5.sp,
                            fontWeight = FontWeight.Medium,
                            color = col.blue,
                        )
                    }
                }
            }

            // ---- Types ----
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    text = "Types",
                    fontSize = 14.sp,
                    fontWeight = FontWeight.Medium,
                    color = col.ink2,
                    modifier = Modifier.padding(horizontal = 4.dp),
                )
                InsetCard {
                    orderedTypes.forEachIndexed { idx, (kind, label) ->
                        if (idx > 0) Hairline(indent = 52.dp)
                        HomeListRow(
                            icon = { KindIcon(kind, col.ink2, Modifier.size(19.dp)) },
                            label = label,
                            count = countsByKind[kind] ?: 0,
                            showZero = false,
                            onClick = { onOpenClips(ClipsFilter.Type(kind)) },
                        )
                    }
                }
            }
        }

        // ---- Optional Add-on: Phone Backup ----
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(
                text = "Add-on",
                fontSize = 14.sp,
                fontWeight = FontWeight.Medium,
                color = col.ink2,
                modifier = Modifier.padding(horizontal = 4.dp),
            )
            InsetCard {
                val pcShort = ui.pcName.ifBlank { "PC" }
                val backupSubtitle = when {
                    ui.counts.pending > 0 -> "${ui.counts.synced} on $pcShort · ${ui.counts.pending} waiting"
                    ui.counts.synced > 0 -> "${ui.counts.synced} backed up to $pcShort"
                    else -> "Optional · Back up photos & folders to $pcShort"
                }
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clickable(onClick = onOpenBackup)
                        .padding(horizontal = 16.dp, vertical = 14.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(34.dp)
                            .clip(RoundedCornerShape(9.dp))
                            .background(col.blueTint),
                        contentAlignment = Alignment.Center,
                    ) {
                        SyncTabIcon(col.blue, Modifier.size(19.dp))
                    }
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Text(
                                text = "Phone Backup",
                                fontSize = 16.sp,
                                fontWeight = FontWeight.Medium,
                                color = col.ink1,
                            )
                            Box(
                                modifier = Modifier
                                    .clip(CircleShape)
                                    .background(col.pillBg)
                                    .border(0.5.dp, col.cardBorder, CircleShape)
                                    .padding(horizontal = 7.dp, vertical = 2.dp),
                            ) {
                                Text(
                                    text = "Add-on",
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = col.ink2,
                                )
                            }
                        }
                        Text(
                            text = backupSubtitle,
                            fontSize = 13.sp,
                            color = col.ink2,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    ChevronIcon(col.ink3, Modifier.size(12.dp))
                }
            }
        }

        Spacer(Modifier.height(16.dp))
    }
}

@Composable
private fun ConnectionStatusPill(
    ui: UiState,
    nowMs: Long,
    onSyncNow: () -> Unit,
) {
    val col = CwTheme.colors
    val pcTitle = ui.pcName.ifBlank { "Home PC" }
    val (dotColor, statusText) = when {
        ui.shelfUnsupported -> col.amberSolid to (if (ui.pcName.isNotBlank()) "Update Cloudwind on ${ui.pcName}" else "Update Cloudwind on your PC")
        ui.pcOnNetwork && ui.shelfPendingCount > 0 -> col.blue to "Syncing ${ui.shelfPendingCount} edit(s)…"
        ui.pcOnNetwork && ui.shelfLastSyncedAtMs > 0L -> col.greenSolid to "Connected · synced ${relativeTimeAgo(ui.shelfLastSyncedAtMs, nowMs)}"
        ui.pcOnNetwork -> col.greenSolid to "Connected on home Wi-Fi"
        ui.shelfPendingCount > 0 -> col.amberSolid to (if (ui.pcName.isNotBlank()) "${ui.pcName} offline · ${ui.shelfPendingCount} pending" else "PC offline · ${ui.shelfPendingCount} pending")
        ui.shelfLastSyncedAtMs > 0L -> col.ink3 to "Offline · synced ${relativeTimeAgo(ui.shelfLastSyncedAtMs, nowMs)}"
        else -> col.ink3 to (if (ui.pcName.isNotBlank()) "Waiting for ${ui.pcName} on home Wi-Fi" else "Waiting for PC on home Wi-Fi")
    }

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .background(col.bgCard)
            .border(0.5.dp, col.cardBorder, RoundedCornerShape(14.dp))
            .clickable(onClick = onSyncNow)
            .padding(horizontal = 14.dp, vertical = 11.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Box(
            Modifier
                .size(8.dp)
                .clip(CircleShape)
                .background(dotColor),
        )
        Text(
            text = pcTitle,
            fontSize = 13.5.sp,
            fontWeight = FontWeight.Medium,
            color = col.ink1,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        Text(
            text = "·",
            fontSize = 13.sp,
            color = col.ink3,
        )
        Text(
            text = statusText,
            fontSize = 13.sp,
            color = col.ink2,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
    }
}

@Composable
private fun HomeListRow(
    icon: @Composable () -> Unit,
    label: String,
    count: Int,
    showZero: Boolean = false,
    onClick: () -> Unit,
) {
    val col = CwTheme.colors
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(52.dp)
            .clickable(onClick = onClick)
            .padding(horizontal = 16.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Box(Modifier.size(22.dp), contentAlignment = Alignment.Center) {
            icon()
        }
        Text(
            text = label,
            fontSize = 16.sp,
            fontWeight = FontWeight.Normal,
            color = col.ink1,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
        if (count > 0 || showZero) {
            Text(
                text = count.toString(),
                fontSize = 15.sp,
                color = col.ink2,
            )
        }
        ChevronIcon(col.ink3, Modifier.size(12.dp))
    }
}

@Composable
private fun NotSyncedBannerCard(
    ops: List<QuarantinedShelfOp>,
    hasCategories: Boolean,
    onMove: (QuarantinedShelfOp) -> Unit,
    onQuickSend: (QuarantinedShelfOp) -> Unit,
    onDelete: (QuarantinedShelfOp) -> Unit,
) {
    val col = CwTheme.colors
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(
            modifier = Modifier.padding(horizontal = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Box(
                Modifier
                    .size(7.dp)
                    .clip(CircleShape)
                    .background(col.amberSolid),
            )
            Text(
                text = "Not synced (${ops.size})",
                fontSize = 14.sp,
                fontWeight = FontWeight.Medium,
                color = col.amber,
            )
        }
        InsetCard {
            // The header shows the full count; handling a row reveals the next one. Keeps the card short.
            ops.take(MAX_NOT_SYNCED_ROWS).forEachIndexed { idx, q ->
                if (idx > 0) Hairline(indent = 16.dp)
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 16.dp, vertical = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Text(
                            text = q.title,
                            fontSize = 15.sp,
                            fontWeight = FontWeight.Medium,
                            color = col.ink1,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = q.error?.takeIf { it.isNotBlank() } ?: q.reason.summary,
                            fontSize = 12.5.sp,
                            color = col.ink2,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Row(
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (q.canMoveToCategory && hasCategories) {
                            TintedBluePill(
                                text = "Move",
                                onClick = { onMove(q) },
                            )
                        }
                        if (q.canQuickSend) {
                            TintedBluePill(
                                text = "Quick Send",
                                onClick = { onQuickSend(q) },
                            )
                        }
                        Box(
                            modifier = Modifier
                                .clip(CircleShape)
                                .background(col.fillSecondary)
                                .clickable { onDelete(q) }
                                .padding(horizontal = 12.dp, vertical = 6.dp),
                        ) {
                            Text(
                                text = "Delete",
                                fontSize = 12.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = col.red,
                            )
                        }
                    }
                }
            }
        }
    }
}

private const val MAX_NOT_SYNCED_ROWS = 5
