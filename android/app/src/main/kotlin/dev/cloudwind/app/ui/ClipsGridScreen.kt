package dev.cloudwind.app.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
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
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.HomeActions
import dev.cloudwind.app.PendingShelfOp
import dev.cloudwind.app.ShelfMirrorEngine
import dev.cloudwind.app.UiState
import dev.cloudwind.app.formatBytes
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync

/**
 * 2-column Clips Grid (All / Favorites / Collection / Type) with search, type filter chips,
 * Paste action, and lazy thumbnail loading. Also renders the dedicated "From your PC" view.
 */
@Composable
fun ClipsGridScreen(
    ui: UiState,
    filter: ClipsFilter,
    homeActions: HomeActions,
    onBack: () -> Unit,
    onSelectClip: (ShelfItem) -> Unit,
    onPaste: (preferredCategoryId: String?) -> Unit,
    onRequestThumb: (String) -> Unit,
    onSearchIds: suspend (String) -> Set<String>? = { null },
) {
    val col = CwTheme.colors
    if (filter == ClipsFilter.FromPc) {
        FromPcFullScreen(ui = ui, a = homeActions, onBack = onBack)
        return
    }

    val nowMs = if (ui.nowSecs > 0L) ui.nowSecs * 1000L else System.currentTimeMillis()
    var searchOpen by remember { mutableStateOf(false) }
    var searchQuery by remember { mutableStateOf("") }
    var searchMatchIds by remember { mutableStateOf<Set<String>?>(null) }
    var chipKind by remember(filter) { mutableStateOf<String?>(null) }
    var chipCategory by remember(filter) { mutableStateOf<String?>(null) }

    LaunchedEffect(searchQuery) {
        val q = searchQuery.trim()
        searchMatchIds = if (q.isEmpty()) null else onSearchIds(q)
    }

    val screenTitle = when (filter) {
        ClipsFilter.All -> "All Clips"
        ClipsFilter.Favorites -> "Favorites"
        ClipsFilter.FromPc -> if (ui.pcName.isNotBlank()) "From ${ui.pcName}" else "From your PC"
        is ClipsFilter.Collection -> ui.shelfCategories.firstOrNull { it.id == filter.categoryId }?.name ?: "Collection"
        is ClipsFilter.Type -> kindLabel(filter.kind)
    }
    val preferredCatId = (filter as? ClipsFilter.Collection)?.categoryId

    val filtered = remember(ui.shelfItems, filter, chipKind, chipCategory, searchQuery, searchMatchIds) {
        val q = searchQuery.trim()
        ui.shelfItems.filter { item ->
            val baseMatch = when (filter) {
                ClipsFilter.All -> true
                ClipsFilter.Favorites -> item.favorite
                ClipsFilter.FromPc -> false
                is ClipsFilter.Collection -> item.category == filter.categoryId
                is ClipsFilter.Type -> item.kind == filter.kind
            }
            if (!baseMatch) return@filter false
            if (chipKind != null && item.kind != chipKind) return@filter false
            if (chipCategory != null && item.category != chipCategory) return@filter false
            if (q.isNotEmpty()) {
                val ids = searchMatchIds
                if (ids != null) item.id in ids || ShelfMirrorEngine.matchesQuery(item, q)
                else ShelfMirrorEngine.matchesQuery(item, q)
            } else {
                true
            }
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(col.bgApp)
            .statusBarsPadding(),
    ) {
        // ---- Top Navigation Row ----
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 10.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = Modifier
                    .size(36.dp)
                    .clip(CircleShape)
                    .background(col.pillBg)
                    .border(0.5.dp, col.cardBorder, CircleShape)
                    .springClickable(onClick = onBack),
                contentAlignment = Alignment.Center,
            ) {
                BackArrowIcon(col.ink1, Modifier.size(16.dp))
            }

            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Row(
                    modifier = Modifier
                        .height(36.dp)
                        .clip(CircleShape)
                        .background(col.pillBg)
                        .border(0.5.dp, col.cardBorder, CircleShape)
                        .springClickable { onPaste(preferredCatId) }
                        .padding(horizontal = 13.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    ClipboardPasteIcon(col.blue, Modifier.size(15.dp))
                    Text("Paste", fontSize = 13.5.sp, fontWeight = FontWeight.SemiBold, color = col.ink1)
                }

                Box(
                    modifier = Modifier
                        .size(36.dp)
                        .clip(CircleShape)
                        .background(if (searchOpen) col.blue else col.pillBg)
                        .border(0.5.dp, col.cardBorder, CircleShape)
                        .springClickable {
                            searchOpen = !searchOpen
                            if (!searchOpen) searchQuery = ""
                        },
                    contentAlignment = Alignment.Center,
                ) {
                    SearchIcon(if (searchOpen) Color.White else col.ink1, Modifier.size(16.dp))
                }
            }
        }

        // ---- Large Title ----
        Text(
            text = screenTitle,
            fontSize = 30.sp,
            fontWeight = FontWeight.Bold,
            letterSpacing = (-0.9).sp,
            color = col.ink1,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.padding(horizontal = 16.dp, vertical = 2.dp),
        )

        // ---- Collapsible Search Bar ----
        AnimatedVisibility(visible = searchOpen) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 8.dp)
                    .height(42.dp)
                    .clip(RoundedCornerShape(12.dp))
                    .background(col.pillBg)
                    .border(0.5.dp, col.cardBorder, RoundedCornerShape(12.dp))
                    .padding(horizontal = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                SearchIcon(col.ink2, Modifier.size(15.dp))
                Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
                    if (searchQuery.isEmpty()) {
                        Text("Search clips…", fontSize = 15.sp, color = col.ink3)
                    }
                    BasicTextField(
                        value = searchQuery,
                        onValueChange = { searchQuery = it },
                        singleLine = true,
                        textStyle = TextStyle(color = col.ink1, fontSize = 15.sp),
                        cursorBrush = SolidColor(col.blue),
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
                if (searchQuery.isNotEmpty()) {
                    Box(
                        modifier = Modifier
                            .size(22.dp)
                            .clip(CircleShape)
                            .background(col.bgElevated)
                            .clickable { searchQuery = "" },
                        contentAlignment = Alignment.Center,
                    ) {
                        CloseIcon(col.ink2, Modifier.size(11.dp))
                    }
                }
            }
        }

        // ---- Filter Chips Row ----
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 10.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (filter is ClipsFilter.Type) {
                FilterPill(
                    label = "All",
                    selected = chipCategory == null,
                    onClick = { chipCategory = null },
                )
                ui.shelfCategories.forEach { cat ->
                    FilterPill(
                        label = cat.name,
                        selected = chipCategory == cat.id,
                        onClick = { chipCategory = if (chipCategory == cat.id) null else cat.id },
                    )
                }
            } else {
                val typeChips = listOf(
                    null to "All",
                    ShelfSync.KIND_TEXT to "Text",
                    ShelfSync.KIND_CODE to "Code",
                    ShelfSync.KIND_LINK to "Link",
                    ShelfSync.KIND_IMAGE to "Image",
                    ShelfSync.KIND_FILE to "File",
                    ShelfSync.KIND_COLOR to "Color",
                )
                typeChips.forEach { (kind, label) ->
                    FilterPill(
                        label = label,
                        kind = kind,
                        selected = chipKind == kind,
                        onClick = { chipKind = kind },
                    )
                }
            }
        }

        // ---- 2-Column Clips Grid ----
        if (filtered.isEmpty()) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(horizontal = 24.dp),
                contentAlignment = Alignment.Center,
            ) {
                Column(
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Text(
                        text = if (searchQuery.isNotBlank()) "No matching clips" else "No clips here yet",
                        fontSize = 18.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = col.ink1,
                    )
                    Text(
                        text = if (searchQuery.isNotBlank()) {
                            "Try a different search or clear the filter."
                        } else {
                            "Tap Paste to add your current clipboard text, or share anything into Cloudwind."
                        },
                        fontSize = 14.sp,
                        color = col.ink2,
                    )
                    if (searchQuery.isBlank()) {
                        Spacer(Modifier.height(4.dp))
                        PillPrimaryButton(
                            text = "Paste from Clipboard",
                            onClick = { onPaste(preferredCatId) },
                        )
                    }
                }
            }
        } else {
            LazyVerticalGrid(
                columns = GridCells.Fixed(2),
                modifier = Modifier
                    .fillMaxSize()
                    .navigationBarsPadding(),
                contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 4.dp, bottom = 28.dp),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                items(filtered, key = { it.id }) { item ->
                    if (item.has_thumb && item.id !in ui.shelfThumbPaths) {
                        LaunchedEffect(item.id) { onRequestThumb(item.id) }
                    }
                    ClipGridCard(
                        item = item,
                        thumbPath = ui.shelfThumbPaths[item.id],
                        nowMs = nowMs,
                        onClick = { onSelectClip(item) },
                    )
                }
            }
        }
    }
}

@Composable
private fun FilterPill(
    label: String,
    kind: String? = null,
    selected: Boolean,
    onClick: () -> Unit,
) {
    val col = CwTheme.colors
    val bg = if (selected) col.blue else col.pillBg
    val fg = if (selected) Color.White else col.ink1
    Row(
        modifier = Modifier
            .height(32.dp)
            .clip(CircleShape)
            .background(bg)
            .then(if (!selected) Modifier.border(0.5.dp, col.cardBorder, CircleShape) else Modifier)
            .springClickable(onClick = onClick)
            .padding(horizontal = 13.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        if (kind != null) {
            KindIcon(kind, fg.copy(alpha = if (selected) 1f else 0.78f), Modifier.size(13.dp))
        }
        Text(
            text = label,
            fontSize = 13.sp,
            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
            color = fg,
            maxLines = 1,
        )
    }
}

@Composable
fun ClipGridCard(
    item: ShelfItem,
    thumbPath: String?,
    nowMs: Long,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val col = CwTheme.colors
    val shape = RoundedCornerShape(16.dp)
    val timeLabel = relativeTimeAgo(item.created.takeIf { it > 0L } ?: item.updated, nowMs)
    val isPending = PendingShelfOp.isPendingId(item.id)

    Box(
        modifier = modifier
            .fillMaxWidth()
            .height(166.dp)
            .clip(shape)
            .background(col.bgCard)
            .border(0.5.dp, col.cardBorder, shape)
            .springClickable(pressedScale = 0.97f, onClick = onClick),
    ) {
        when (item.kind) {
            ShelfSync.KIND_COLOR -> {
                val hex = (item.color ?: item.text ?: "#0A84FF").trim()
                val swatch = parseHexColor(hex, col.blue)
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .background(swatch),
                )
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(86.dp)
                        .align(Alignment.BottomCenter)
                        .background(
                            Brush.verticalGradient(
                                listOf(Color.Transparent, Color(0xB8000000)),
                            ),
                        ),
                )
                Column(
                    modifier = Modifier
                        .align(Alignment.BottomStart)
                        .fillMaxWidth()
                        .padding(12.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        text = hex.uppercase(),
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                        fontFamily = FontFamily.Monospace,
                        color = Color.White,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    CardMetaFooter(item = item, timeLabel = timeLabel, isPending = isPending, onDarkImage = true)
                }
            }

            ShelfSync.KIND_IMAGE -> {
                ShelfThumbImage(
                    path = thumbPath,
                    modifier = Modifier.fillMaxSize(),
                    contentScale = ContentScale.Crop,
                    placeholder = {
                        ArtworkThumbnail(
                            art = thumbArtForItem(item.name.orEmpty(), "", false, item.id.hashCode().toLong()),
                            modifier = Modifier.fillMaxSize(),
                            cornerRadius = 0.dp,
                        )
                    },
                )
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(92.dp)
                        .align(Alignment.BottomCenter)
                        .background(
                            Brush.verticalGradient(
                                listOf(Color.Transparent, Color(0xD9000000)),
                            ),
                        ),
                )
                Column(
                    modifier = Modifier
                        .align(Alignment.BottomStart)
                        .fillMaxWidth()
                        .padding(12.dp),
                    verticalArrangement = Arrangement.spacedBy(3.dp),
                ) {
                    Text(
                        text = item.name?.takeIf { it.isNotBlank() } ?: "Image",
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Medium,
                        color = Color.White,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    CardMetaFooter(
                        item = item,
                        timeLabel = timeLabel,
                        isPending = isPending,
                        onDarkImage = true,
                        trailingText = if (item.size > 0L) formatBytes(item.size) else null,
                    )
                }
            }

            ShelfSync.KIND_LINK -> {
                val url = item.url ?: item.text.orEmpty()
                val host = ShelfMirrorEngine.extractHost(url) ?: url
                val title = item.title?.takeIf { it.isNotBlank() }
                if (thumbPath != null) {
                    ShelfThumbImage(
                        path = thumbPath,
                        modifier = Modifier.fillMaxSize(),
                        contentScale = ContentScale.Crop,
                    )
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(104.dp)
                            .align(Alignment.BottomCenter)
                            .background(
                                Brush.verticalGradient(
                                    listOf(Color.Transparent, Color(0xE0000000)),
                                ),
                            ),
                    )
                    Column(
                        modifier = Modifier
                            .align(Alignment.BottomStart)
                            .fillMaxWidth()
                            .padding(12.dp),
                        verticalArrangement = Arrangement.spacedBy(3.dp),
                    ) {
                        Text(
                            text = title ?: host,
                            fontSize = 13.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = Color.White,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                        if (title != null) {
                            Text(
                                text = host,
                                fontSize = 11.5.sp,
                                color = Color(0xCCFFFFFF),
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        CardMetaFooter(item = item, timeLabel = timeLabel, isPending = isPending, onDarkImage = true)
                    }
                } else {
                    Column(
                        modifier = Modifier
                            .fillMaxSize()
                            .padding(13.dp),
                        verticalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            Box(
                                modifier = Modifier
                                    .size(28.dp)
                                    .clip(RoundedCornerShape(8.dp))
                                    .background(col.blueTint),
                                contentAlignment = Alignment.Center,
                            ) {
                                LinkTypeIcon(col.blue, Modifier.size(15.dp))
                            }
                            Text(
                                text = title ?: host,
                                fontSize = 14.sp,
                                lineHeight = 18.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = col.ink1,
                                maxLines = 3,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = host,
                                fontSize = 12.sp,
                                color = col.blue,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        CardMetaFooter(item = item, timeLabel = timeLabel, isPending = isPending, onDarkImage = false)
                    }
                }
            }

            ShelfSync.KIND_FILE -> {
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(13.dp),
                    verticalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Box(
                            modifier = Modifier
                                .size(34.dp)
                                .clip(RoundedCornerShape(9.dp))
                                .background(col.bgElevated),
                            contentAlignment = Alignment.Center,
                        ) {
                            FileDocTileIcon(col.ink1, Modifier.size(18.dp))
                        }
                        Text(
                            text = item.name?.takeIf { it.isNotBlank() } ?: "File",
                            fontSize = 14.sp,
                            lineHeight = 18.5.sp,
                            fontWeight = FontWeight.Medium,
                            color = col.ink1,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    CardMetaFooter(
                        item = item,
                        timeLabel = timeLabel,
                        isPending = isPending,
                        onDarkImage = false,
                        trailingText = if (item.size > 0L) formatBytes(item.size) else null,
                    )
                }
            }

            else -> {
                val isCode = item.kind == ShelfSync.KIND_CODE
                val body = (item.text ?: item.title ?: item.name ?: "").trim()
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(13.dp),
                    verticalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text(
                        text = body.ifEmpty { "(empty)" },
                        fontSize = if (isCode) 12.5.sp else 13.5.sp,
                        lineHeight = if (isCode) 17.5.sp else 18.5.sp,
                        fontFamily = if (isCode) FontFamily.Monospace else FontFamily.Default,
                        color = col.ink1,
                        maxLines = 5,
                        overflow = TextOverflow.Ellipsis,
                    )
                    CardMetaFooter(item = item, timeLabel = timeLabel, isPending = isPending, onDarkImage = false)
                }
            }
        }

        // Top-right favorite star badge
        if (item.favorite) {
            Box(
                modifier = Modifier
                    .align(Alignment.TopEnd)
                    .padding(9.dp)
                    .size(22.dp)
                    .clip(CircleShape)
                    .background(Color(0x99000000)),
                contentAlignment = Alignment.Center,
            ) {
                StarIcon(col.amberSolid, filled = true, modifier = Modifier.size(12.dp))
            }
        }
    }
}

@Composable
private fun CardMetaFooter(
    item: ShelfItem,
    timeLabel: String,
    isPending: Boolean,
    onDarkImage: Boolean,
    trailingText: String? = null,
) {
    val col = CwTheme.colors
    val subColor = if (onDarkImage) Color(0xCCFFFFFF) else col.ink2
    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp),
            modifier = Modifier.weight(1f, fill = false),
        ) {
            if (isPending) {
                Box(
                    Modifier
                        .size(6.dp)
                        .clip(CircleShape)
                        .background(col.amberSolid),
                )
            } else {
                KindIcon(item.kind, subColor, Modifier.size(12.dp))
            }
            Text(
                text = if (isPending) "Queued" else timeLabel.ifEmpty { kindLabel(item.kind) },
                fontSize = 11.5.sp,
                color = subColor,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        if (!trailingText.isNullOrBlank()) {
            Spacer(Modifier.width(6.dp))
            Text(
                text = trailingText,
                fontSize = 11.sp,
                color = subColor,
                maxLines = 1,
            )
        }
    }
}

@Composable
private fun FromPcFullScreen(
    ui: UiState,
    a: HomeActions,
    onBack: () -> Unit,
) {
    val col = CwTheme.colors
    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(col.bgApp)
            .statusBarsPadding()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 16.dp)
            .navigationBarsPadding(),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = Modifier
                    .size(36.dp)
                    .clip(CircleShape)
                    .background(col.pillBg)
                    .border(0.5.dp, col.cardBorder, CircleShape)
                    .springClickable(onClick = onBack),
                contentAlignment = Alignment.Center,
            ) {
                BackArrowIcon(col.ink1, Modifier.size(16.dp))
            }
        }
        Text(
            text = if (ui.pcName.isNotBlank()) "From ${ui.pcName}" else "From your PC",
            fontSize = 30.sp,
            fontWeight = FontWeight.Bold,
            letterSpacing = (-0.9).sp,
            color = col.ink1,
        )
        FromPcCard(ui = ui, a = a, maxRows = 50)
        Spacer(Modifier.height(16.dp))
    }
}
