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
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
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
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.CLIP_VIDEO
import dev.cloudwind.app.HomeActions
import dev.cloudwind.app.PendingShelfOp
import dev.cloudwind.app.ShelfMirrorEngine
import dev.cloudwind.app.UiState
import dev.cloudwind.app.clipType
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync

/**
 * 2-column Clips Grid (All / Favorites / Collection / Type) with search, type filter chips,
 * and lazy thumbnail loading. Also renders the dedicated "From your PC" view.
 */
@Composable
fun ClipsGridScreen(
    ui: UiState,
    filter: ClipsFilter,
    homeActions: HomeActions,
    onBack: () -> Unit,
    onSelectClip: (ShelfItem) -> Unit,
    onRequestThumb: (String) -> Unit,
    onSearchIds: suspend (String) -> Set<String>? = { null },
    onAddFilesToCategory: (String) -> Unit = {},
) {
    val col = CwTheme.colors
    if (filter == ClipsFilter.FromPc) {
        FromPcFullScreen(ui = ui, a = homeActions, onBack = onBack)
        return
    }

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

    val filtered = remember(ui.shelfItems, filter, chipKind, chipCategory, searchQuery, searchMatchIds) {
        val q = searchQuery.trim()
        ui.shelfItems.filter { item ->
            val baseMatch = when (filter) {
                ClipsFilter.All -> true
                ClipsFilter.Favorites -> item.favorite
                ClipsFilter.FromPc -> false
                is ClipsFilter.Collection -> item.category == filter.categoryId
                is ClipsFilter.Type -> item.clipType == filter.kind
            }
            if (!baseMatch) return@filter false
            if (chipKind != null && item.clipType != chipKind) return@filter false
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

    val isCategoryScreen = filter is ClipsFilter.Collection

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(col.bgApp),
    ) {
        Column(
            modifier = Modifier
                .fillMaxSize()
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
                    CLIP_VIDEO to "Video",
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
                            "Share from another app and choose Add to category."
                        },
                        fontSize = 14.sp,
                        color = col.ink2,
                    )
                }
            }
        } else {
            LazyVerticalGrid(
                columns = GridCells.Fixed(2),
                modifier = Modifier
                    .fillMaxSize()
                    .navigationBarsPadding(),
                contentPadding = PaddingValues(
                    start = 16.dp,
                    end = 16.dp,
                    top = 4.dp,
                    bottom = if (isCategoryScreen) FabScrollClearance else 28.dp,
                ),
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
                        onClick = { onSelectClip(item) },
                    )
                }
            }
        }
        }

        if (filter is ClipsFilter.Collection) {
            AddToCategoryFab(
                categoryName = screenTitle,
                onClick = { onAddFilesToCategory(filter.categoryId) },
                modifier = Modifier.align(Alignment.BottomEnd),
            )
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
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    mediaUri: String? = null,
) {
    val col = CwTheme.colors
    val shape = RoundedCornerShape(16.dp)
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
        when (val kind = item.clipType) {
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
                Text(
                    modifier = Modifier
                        .align(Alignment.BottomStart)
                        .fillMaxWidth()
                        .padding(12.dp),
                    text = hex.uppercase(),
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                    fontFamily = FontFamily.Monospace,
                    color = Color.White,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }

            ShelfSync.KIND_IMAGE, CLIP_VIDEO -> {
                ShelfThumbImage(
                    path = thumbPath,
                    mediaUri = mediaUri,
                    modifier = Modifier.fillMaxSize(),
                    contentScale = ContentScale.Crop,
                    placeholder = {
                        if (kind == ShelfSync.KIND_IMAGE) ArtworkThumbnail(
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
                if (kind == CLIP_VIDEO) {
                    VideoPlayBadge(Modifier.align(Alignment.Center))
                }
                Text(
                    modifier = Modifier
                        .align(Alignment.BottomStart)
                        .fillMaxWidth()
                        .padding(12.dp),
                    text = item.name?.takeIf { it.isNotBlank() } ?: kindLabel(kind),
                    fontSize = 13.sp,
                    fontWeight = FontWeight.Medium,
                    color = Color.White,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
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
                    Text(
                        modifier = Modifier
                            .align(Alignment.BottomStart)
                            .fillMaxWidth()
                            .padding(12.dp),
                        text = title ?: host,
                        fontSize = 13.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = Color.White,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                } else {
                    Column(
                        modifier = Modifier
                            .fillMaxSize()
                            .padding(13.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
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
                    }
                }
            }

            ShelfSync.KIND_FILE -> {
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(13.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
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
            }

            else -> {
                val isCode = item.kind == ShelfSync.KIND_CODE
                val body = (item.text ?: item.title ?: item.name ?: "").trim()
                Text(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(13.dp),
                    text = body.ifEmpty { "(empty)" },
                    fontSize = if (isCode) 12.5.sp else 13.5.sp,
                    lineHeight = if (isCode) 17.5.sp else 18.5.sp,
                    fontFamily = if (isCode) FontFamily.Monospace else FontFamily.Default,
                    color = col.ink1,
                    maxLines = 5,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }

        if (isPending) {
            Box(
                Modifier.align(Alignment.BottomEnd)
                    .padding(10.dp)
                    .size(8.dp)
                    .clip(CircleShape)
                    .background(col.amberSolid)
                    .semantics { contentDescription = "Queued" },
            )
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
        FromPcCard(ui = ui, a = a)
    }
}
