package dev.cloudwind.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.CLIP_VIDEO
import dev.cloudwind.app.PendingShelfOp
import dev.cloudwind.app.clipType
import dev.cloudwind.app.isFileClip
import dev.cloudwind.app.formatBytes
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ClipDetailSheet(
    item: ShelfItem,
    categories: List<ShelfCategory>,
    thumbPath: String?,
    onDismiss: () -> Unit,
    onMoveCategory: ((String) -> Unit)? = null,
    onToggleFavorite: (() -> Unit)? = null,
    onDelete: (() -> Unit)? = null,
    onCopy: ((resolvedText: String?) -> Unit)? = null,
    onOpen: (() -> Unit)? = null,
    onShare: ((resolvedText: String?) -> Unit)? = null,
    onLoadFullText: suspend (ShelfItem) -> String? = { it.text },
    primaryLabel: String? = null,
    mediaUri: String? = null,
    removeLabel: String = "Delete clip",
) {
    val col = CwTheme.colors
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = col.sheetBg,
        shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
        dragHandle = {
            Box(
                Modifier
                    .padding(top = 10.dp, bottom = 6.dp)
                    .size(width = 36.dp, height = 4.5.dp)
                    .clip(CircleShape)
                    .background(col.ink3),
            )
        },
    ) {
        ClipDetailContent(
            item = item,
            categories = categories,
            thumbPath = thumbPath,
            onDismiss = onDismiss,
            onMoveCategory = onMoveCategory,
            onToggleFavorite = onToggleFavorite,
            onDelete = onDelete,
            onCopy = onCopy,
            onOpen = onOpen,
            onShare = onShare,
            onLoadFullText = onLoadFullText,
            primaryLabel = primaryLabel,
            mediaUri = mediaUri,
            removeLabel = removeLabel,
        )
    }
}

/** Standalone composable body so it can be rendered both in [ClipDetailSheet] and Paparazzi screenshots. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun ClipDetailContent(
    item: ShelfItem,
    categories: List<ShelfCategory>,
    thumbPath: String?,
    onDismiss: () -> Unit,
    onMoveCategory: ((String) -> Unit)? = null,
    onToggleFavorite: (() -> Unit)? = null,
    onDelete: (() -> Unit)? = null,
    onCopy: ((resolvedText: String?) -> Unit)? = null,
    onOpen: (() -> Unit)? = null,
    onShare: ((resolvedText: String?) -> Unit)? = null,
    onLoadFullText: suspend (ShelfItem) -> String? = { it.text },
    primaryLabel: String? = null,
    mediaUri: String? = null,
    removeLabel: String = "Delete clip",
) {
    val col = CwTheme.colors
    var catMenuOpen by remember { mutableStateOf(false) }
    var fullText by remember(item.id, item.text) { mutableStateOf(item.text) }
    var loadingFullText by remember(item.id) { mutableStateOf(false) }

    val needsFullText = item.has_file &&
        (item.kind == ShelfSync.KIND_TEXT || item.kind == ShelfSync.KIND_CODE) &&
        !PendingShelfOp.isPendingId(item.id)

    LaunchedEffect(item.id, needsFullText) {
        if (needsFullText) {
            loadingFullText = true
            val fetched = onLoadFullText(item)
            if (!fetched.isNullOrEmpty()) fullText = fetched
            loadingFullText = false
        }
    }

    val currentCategory = categories.firstOrNull { it.id == item.category }
    val kind = item.clipType
    val catName = currentCategory?.name ?: if (onMoveCategory == null) kindLabel(kind) else "Collection"
    val catColor = parseHexColor(currentCategory?.color, col.blue)
    val isPending = PendingShelfOp.isPendingId(item.id)
    val openAction = onOpen.takeIf { kind == ShelfSync.KIND_LINK || item.isFileClip }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(col.sheetBg)
            .navigationBarsPadding()
            .verticalScroll(rememberScrollState())
            .padding(start = 20.dp, end = 20.dp, top = 6.dp, bottom = 24.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        // ---- Top Action Bar: Kind + Category Dropdown | Star | Delete | Close ----
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box {
                Row(
                    modifier = Modifier
                        .height(36.dp)
                        .clip(CircleShape)
                        .background(col.pillBg)
                        .border(0.5.dp, col.cardBorder, CircleShape)
                        .then(if (onMoveCategory != null && categories.isNotEmpty()) Modifier.clickable { catMenuOpen = true } else Modifier)
                        .padding(horizontal = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    KindIcon(kind, catColor, Modifier.size(15.dp))
                    Text(
                        text = catName,
                        fontSize = 14.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = col.ink1,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (onMoveCategory != null) ChevronIcon(col.ink3, Modifier.size(11.dp).rotate(90f))
                }
                DropdownMenu(
                    expanded = catMenuOpen,
                    onDismissRequest = { catMenuOpen = false },
                    containerColor = col.menuBg,
                    shape = RoundedCornerShape(14.dp),
                ) {
                    categories.forEach { cat ->
                        DropdownMenuItem(
                            text = {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                                ) {
                                    FolderFilledIcon(parseHexColor(cat.color, col.blue), Modifier.size(16.dp))
                                    Text(cat.name, fontSize = 15.sp, color = col.ink1)
                                    if (cat.id == item.category) {
                                        Spacer(Modifier.weight(1f))
                                        CheckSmallIcon(col.blue, Modifier.size(14.dp))
                                    }
                                }
                            },
                            onClick = {
                                catMenuOpen = false
                                onMoveCategory?.invoke(cat.id)
                            },
                        )
                    }
                }
            }

            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                if (onToggleFavorite != null) DetailIconButton(
                    label = if (item.favorite) "Unfavorite" else "Favorite",
                    bg = if (item.favorite) col.amberTint else col.pillBg,
                    onClick = onToggleFavorite,
                ) {
                    StarIcon(
                        tint = if (item.favorite) col.amberSolid else col.ink2,
                        filled = item.favorite,
                        modifier = Modifier.size(17.dp),
                    )
                }
                if (onDelete != null) DetailIconButton(label = removeLabel, bg = col.redTint, onClick = onDelete) {
                    TrashIcon(col.red, Modifier.size(16.dp))
                }
                DetailIconButton(label = "Close details", bg = col.pillBg, onClick = onDismiss) {
                    CloseIcon(col.ink2, Modifier.size(13.dp))
                }
            }
        }

        // ---- Preview Area ----
        when (kind) {
            ShelfSync.KIND_COLOR -> {
                val hex = (item.color ?: item.text ?: "#0A84FF").trim().uppercase()
                val swatch = parseHexColor(hex, col.blue)
                val ink = contrastInkOn(swatch)
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(148.dp)
                        .clip(RoundedCornerShape(18.dp))
                        .background(swatch)
                        .border(0.5.dp, col.cardBorder, RoundedCornerShape(18.dp))
                        .padding(18.dp),
                    contentAlignment = Alignment.BottomStart,
                ) {
                    Text(
                        text = hex,
                        fontSize = 24.sp,
                        fontWeight = FontWeight.Bold,
                        fontFamily = FontFamily.Monospace,
                        color = ink,
                    )
                }
            }

            ShelfSync.KIND_IMAGE, CLIP_VIDEO -> {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(220.dp)
                        .clip(RoundedCornerShape(18.dp))
                        .background(col.bgCard)
                        .border(0.5.dp, col.cardBorder, RoundedCornerShape(18.dp)),
                    contentAlignment = Alignment.Center,
                ) {
                    ShelfThumbImage(
                        path = thumbPath,
                        mediaUri = mediaUri,
                        modifier = Modifier.fillMaxWidth().height(220.dp),
                        contentScale = ContentScale.Crop,
                        placeholder = {
                            if (kind == ShelfSync.KIND_IMAGE) ArtworkThumbnail(
                                art = thumbArtForItem(item.name.orEmpty(), "", false, item.id.hashCode().toLong()),
                                modifier = Modifier.fillMaxWidth().height(220.dp),
                                cornerRadius = 0.dp,
                            )
                        },
                    )
                    if (kind == CLIP_VIDEO) VideoPlayBadge()
                }
                item.name?.takeIf { it.isNotBlank() }?.let {
                    Text(it, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = col.ink1)
                }
            }

            ShelfSync.KIND_LINK -> {
                val url = item.url ?: item.text.orEmpty()
                if (thumbPath != null) {
                    ShelfThumbImage(
                        path = thumbPath,
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(160.dp)
                            .clip(RoundedCornerShape(16.dp)),
                        contentScale = ContentScale.Crop,
                    )
                }
                val itemTitle = item.title
                if (!itemTitle.isNullOrBlank()) {
                    Text(
                        text = itemTitle,
                        fontSize = 17.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = col.ink1,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(14.dp))
                        .background(col.bgCard)
                        .border(0.5.dp, col.cardBorder, RoundedCornerShape(14.dp))
                        .then(if (openAction != null) Modifier.clickable(onClick = openAction) else Modifier)
                        .padding(horizontal = 14.dp, vertical = 13.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text(
                        text = url,
                        fontSize = 14.sp,
                        color = col.ink1,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    if (openAction != null) Box(
                        modifier = Modifier
                            .size(28.dp)
                            .clip(CircleShape)
                            .background(col.bgElevated),
                        contentAlignment = Alignment.Center,
                    ) {
                        ExternalLinkIcon(col.ink1, Modifier.size(14.dp))
                    }
                }
            }

            ShelfSync.KIND_FILE -> {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(16.dp))
                        .background(col.bgCard)
                        .border(0.5.dp, col.cardBorder, RoundedCornerShape(16.dp))
                        .padding(16.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(46.dp)
                            .clip(RoundedCornerShape(12.dp))
                            .background(col.bgElevated),
                        contentAlignment = Alignment.Center,
                    ) {
                        FileDocTileIcon(col.ink1, Modifier.size(22.dp))
                    }
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                        Text(
                            text = item.name?.takeIf { it.isNotBlank() } ?: "File",
                            fontSize = 16.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = col.ink1,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = listOfNotNull(
                                item.mime?.takeIf { it.isNotBlank() },
                                item.size.takeIf { it > 0L }?.let(::formatBytes),
                            ).joinToString(" · ").ifEmpty { "Stored on PC" },
                            fontSize = 13.sp,
                            color = col.ink2,
                        )
                    }
                }
            }

            else -> {
                val isCode = item.kind == ShelfSync.KIND_CODE
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 96.dp, max = 240.dp)
                        .clip(RoundedCornerShape(16.dp))
                        .background(col.bgCard)
                        .border(0.5.dp, col.cardBorder, RoundedCornerShape(16.dp))
                        .verticalScroll(rememberScrollState())
                        .padding(15.dp),
                ) {
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text(
                            text = fullText?.takeIf { it.isNotEmpty() } ?: "(empty)",
                            fontSize = if (isCode) 13.sp else 15.sp,
                            lineHeight = if (isCode) 19.sp else 21.sp,
                            fontFamily = if (isCode) FontFamily.Monospace else FontFamily.Default,
                            color = col.ink1,
                        )
                        if (loadingFullText) {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                CircularProgressIndicator(modifier = Modifier.size(14.dp), strokeWidth = 2.dp, color = col.blue)
                                Text("Loading full text from PC…", fontSize = 12.sp, color = col.ink2)
                            }
                        }
                    }
                }
            }
        }

        FlowRow(
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            val createdMs = item.created.takeIf { it > 0L } ?: item.updated
            if (createdMs > 0L) DetailMetaChip(label = "Created", value = formatClipDate(createdMs))
            val itemSource = item.source
            if (!itemSource.isNullOrBlank()) {
                DetailMetaChip(label = "Source", value = itemSource)
            }
            if (item.size > 0L) {
                DetailMetaChip(label = "Size", value = formatBytes(item.size))
            }
            if (isPending) {
                DetailMetaChip(label = "Sync", value = "Queued — will sync when PC is reachable", valueColor = col.amber)
            }
        }

        // ---- Primary Copy Button + Open / Share Secondary Row ----
        val copyBg = if (col.isDark) Color.White else col.blue
        val copyFg = if (col.isDark) Color(0xFF0A0A0C) else Color.White
        if (onCopy != null) Row(
            modifier = Modifier
                .fillMaxWidth()
                .height(50.dp)
                .clip(RoundedCornerShape(14.dp))
                .background(copyBg)
                .springClickable(pressedScale = 0.98f) { onCopy(fullText) },
            horizontalArrangement = Arrangement.Center,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (primaryLabel == null) {
                CopyIcon(copyFg, Modifier.size(17.dp))
                Spacer(Modifier.width(8.dp))
            }
            Text(
                text = primaryLabel ?: if (item.isFileClip) "Copy / Save to Phone" else "Copy to clipboard",
                fontSize = 16.sp,
                fontWeight = FontWeight.SemiBold,
                color = copyFg,
            )
        }

        if (openAction != null || onShare != null) Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            if (openAction != null) {
                Row(
                    modifier = Modifier
                        .weight(1f)
                        .height(44.dp)
                        .clip(RoundedCornerShape(13.dp))
                        .background(col.pillBg)
                        .border(0.5.dp, col.cardBorder, RoundedCornerShape(13.dp))
                        .springClickable(onClick = openAction),
                    horizontalArrangement = Arrangement.Center,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    ExternalLinkIcon(col.ink1, Modifier.size(15.dp))
                    Spacer(Modifier.width(6.dp))
                    Text("Open", fontSize = 14.5.sp, fontWeight = FontWeight.Medium, color = col.ink1)
                }
            }
            if (onShare != null) Row(
                modifier = Modifier
                    .weight(1f)
                    .height(44.dp)
                    .clip(RoundedCornerShape(13.dp))
                    .background(col.pillBg)
                    .border(0.5.dp, col.cardBorder, RoundedCornerShape(13.dp))
                    .springClickable { onShare(fullText) },
                horizontalArrangement = Arrangement.Center,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                ShareIcon(col.ink1, Modifier.size(15.dp))
                Spacer(Modifier.width(6.dp))
                Text("Share", fontSize = 14.5.sp, fontWeight = FontWeight.Medium, color = col.ink1)
            }
        }
    }
}

@Composable
private fun DetailIconButton(
    label: String,
    bg: Color,
    onClick: () -> Unit,
    icon: @Composable () -> Unit,
) {
    Box(
        modifier = Modifier
            .size(36.dp)
            .clip(CircleShape)
            .background(bg)
            .semantics { contentDescription = label }
            .springClickable(onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        icon()
    }
}

@Composable
private fun DetailMetaChip(
    label: String,
    value: String,
    valueColor: Color = CwTheme.colors.ink1,
) {
    val col = CwTheme.colors
    Text(
        text = buildAnnotatedString {
            withStyle(SpanStyle(color = col.ink2)) { append(label) }
            append("  ")
            append(value)
        },
        modifier = Modifier
            .clip(RoundedCornerShape(8.dp))
            .background(col.pillBg)
            .padding(horizontal = 8.dp, vertical = 5.dp),
        fontSize = 12.sp,
        lineHeight = 16.sp,
        color = valueColor,
    )
}

/** Modal bottom sheet for creating or editing a shared collection. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun CategoryEditorSheet(
    editing: ShelfCategory?,
    onDismiss: () -> Unit,
    onSave: (name: String, colorHex: String) -> Unit,
    onDelete: (() -> Unit)? = null,
) {
    val col = CwTheme.colors
    var name by remember(editing) { mutableStateOf(editing?.name.orEmpty()) }
    var selectedHex by remember(editing) { mutableStateOf(editing?.color ?: CollectionPalette.first().first) }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = col.sheetBg,
        shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .padding(horizontal = 20.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            Text(
                text = if (editing == null) "New Collection" else "Edit Collection",
                fontSize = 20.sp,
                fontWeight = FontWeight.Bold,
                color = col.ink1,
            )
            OutlinedTextField(
                value = name,
                onValueChange = { name = it },
                singleLine = true,
                placeholder = { Text("Collection name", color = col.ink3) },
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(14.dp),
                colors = OutlinedTextFieldDefaults.colors(
                    focusedBorderColor = col.blue,
                    unfocusedBorderColor = col.hairline,
                    focusedTextColor = col.ink1,
                    unfocusedTextColor = col.ink1,
                ),
            )

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                CollectionPalette.forEach { (hex, swatch) ->
                    val active = hex.equals(selectedHex, ignoreCase = true)
                    Box(
                        modifier = Modifier
                            .size(34.dp)
                            .clip(CircleShape)
                            .background(swatch)
                            .then(if (active) Modifier.border(2.5.dp, Color.White, CircleShape) else Modifier)
                            .clickable { selectedHex = hex },
                        contentAlignment = Alignment.Center,
                    ) {
                        if (active) CheckSmallIcon(Color.White, Modifier.size(14.dp))
                    }
                }
            }

            SheetFullButton(
                text = if (editing == null) "Create Collection" else "Save Changes",
                enabled = name.trim().isNotEmpty(),
                onClick = { onSave(name.trim(), selectedHex) },
            )
            if (editing != null && onDelete != null) {
                SheetFullButton(
                    text = "Delete Collection",
                    bg = col.redTint,
                    fg = col.red,
                    onClick = onDelete,
                )
            }
            Spacer(Modifier.height(10.dp))
        }
    }
}

/** Quick picker when pasting clipboard text from Home / All Clips. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun CategoryPickerSheet(
    title: String,
    previewText: String,
    categories: List<ShelfCategory>,
    recentOrder: Map<String, Long>,
    onDismiss: () -> Unit,
    onPick: (ShelfCategory) -> Unit,
    onCreateNew: () -> Unit,
) {
    val col = CwTheme.colors
    val sorted = remember(categories, recentOrder) {
        categories.sortedWith(
            compareByDescending<ShelfCategory> { recentOrder[it.id] ?: 0L }
                .thenBy { it.order }
                .thenBy { it.name.lowercase() },
        )
    }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = col.sheetBg,
        shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .padding(horizontal = 20.dp, vertical = 10.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Text(title, fontSize = 20.sp, fontWeight = FontWeight.Bold, color = col.ink1)
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(12.dp))
                    .background(col.bgCard)
                    .padding(12.dp),
            ) {
                Text(
                    text = previewText.trim(),
                    fontSize = 13.5.sp,
                    color = col.ink2,
                    maxLines = 3,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            InsetCard {
                if (sorted.isEmpty()) {
                    Text(
                        text = "Create a collection first to save clips.",
                        fontSize = 14.5.sp,
                        color = col.ink2,
                        modifier = Modifier.padding(16.dp),
                    )
                } else {
                    sorted.forEachIndexed { idx, cat ->
                        if (idx > 0) Hairline(indent = 50.dp)
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(52.dp)
                                .clickable { onPick(cat) }
                                .padding(horizontal = 16.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(14.dp),
                        ) {
                            FolderFilledIcon(parseHexColor(cat.color, col.blue), Modifier.size(20.dp))
                            Text(cat.name, fontSize = 16.sp, color = col.ink1, modifier = Modifier.weight(1f))
                            ChevronIcon(col.ink3, Modifier.size(12.dp))
                        }
                    }
                }
                Hairline(indent = 50.dp)
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(50.dp)
                        .clickable(onClick = onCreateNew)
                        .padding(horizontal = 16.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    PlusIcon(col.blue, Modifier.size(15.dp))
                    Text("New Collection", fontSize = 15.5.sp, fontWeight = FontWeight.Medium, color = col.blue)
                }
            }
            Spacer(Modifier.height(12.dp))
        }
    }
}
