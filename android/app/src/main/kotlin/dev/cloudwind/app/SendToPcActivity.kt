package dev.cloudwind.app

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.provider.OpenableColumns
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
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
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.lifecycleScope
import dev.cloudwind.app.ui.ChevronIcon
import dev.cloudwind.app.ui.CloudwindDesignTheme
import dev.cloudwind.app.ui.CollectionPalette
import dev.cloudwind.app.ui.CwTheme
import dev.cloudwind.app.ui.FolderFilledIcon
import dev.cloudwind.app.ui.Hairline
import dev.cloudwind.app.ui.InsetCard
import dev.cloudwind.app.ui.PillPrimaryButton
import dev.cloudwind.app.ui.PillSecondaryButton
import dev.cloudwind.app.ui.PlusIcon
import dev.cloudwind.app.ui.parseHexColor
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfSync
import java.io.File
import java.io.IOException
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

internal enum class ShareDestination {
    QUICK_SEND, CATEGORY;

    companion object {
        fun forComponent(className: String?): ShareDestination? = when (className?.substringAfterLast('.')) {
            "QuickSendAlias" -> QUICK_SEND
            "AddToCloudwindAlias" -> CATEGORY
            else -> null
        }
    }
}

class SendToPcActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val uris = SendQueue.extractUris(intent)
        val mimeHint = intent.type
        val sharedText = if (uris.isEmpty()) {
            intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()?.takeIf { it.isNotBlank() }
        } else {
            null
        }

        when (ShareDestination.forComponent(intent.component?.className)) {
            ShareDestination.QUICK_SEND -> lifecycleScope.launch {
                val ctx = applicationContext
                val message = withContext(Dispatchers.IO) {
                    if (!SecureStore(ctx).hasPairing()) return@withContext "Open Slipstream to pair your PC first"
                    if (uris.isEmpty() && sharedText == null) return@withContext "Nothing to send"
                    val queue = SendQueue(ctx)
                    var queued = 0
                    try {
                        for (uri in uris) {
                            queue.stageUri(ctx, uri, mimeHint, SendDelivery.QUICK)
                            queued++
                        }
                        if (sharedText != null) {
                            queue.stageText(sharedText, SendDelivery.QUICK)
                            queued++
                        }
                        if (Device.onLocalNetwork(ctx)) "Queued for Quick Send" else waitingForPc(Settings(ctx))
                    } catch (e: IOException) {
                        if (queued == 0) e.message ?: "Couldn't read shared items"
                        else "Queued $queued. Couldn't read the remaining items."
                    } catch (_: SecurityException) {
                        if (queued == 0) "Couldn't access shared items"
                        else "Queued $queued. Couldn't access the remaining items."
                    } finally {
                        if (queued > 0) SendScheduler.enqueueBackground(ctx)
                    }
                }
                Toast.makeText(ctx, message, Toast.LENGTH_SHORT).show()
                finish()
            }
            ShareDestination.CATEGORY -> setContent {
                CloudwindDesignTheme(dark = Settings(applicationContext).darkTheme) {
                    AddToCategorySheetHost(
                        uris = uris,
                        mimeHint = mimeHint,
                        sharedText = sharedText,
                        onOpenApp = {
                            startActivity(Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                            finish()
                        },
                        onDismiss = { finish() },
                    )
                }
            }
            null -> finish()
        }
    }
}

private sealed interface AddPhase {
    data object Pick : AddPhase
    data object Creating : AddPhase
    data class Saving(val categoryName: String) : AddPhase
    data object QuickSending : AddPhase
    data class TooLarge(val fileName: String, val sizeBytes: Long) : AddPhase
    data object NotPaired : AddPhase
    data class Error(val message: String) : AddPhase
}

private class ShelfFileTooLargeException(val fileName: String, val sizeBytes: Long) :
    IOException("$fileName is larger than the 50 MB category limit")

private data class ProbedUriMeta(
    val name: String,
    val mime: String,
    val sizeBytes: Long,
)

private fun probeUriMeta(ctx: Context, uri: Uri, mimeHint: String?): ProbedUriMeta {
    val resolver = ctx.contentResolver
    var displayName: String? = null
    var knownSize = -1L
    try {
        resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
            if (c.moveToFirst()) {
                val nameIdx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (nameIdx >= 0 && !c.isNull(nameIdx)) displayName = c.getString(nameIdx)
                val sizeIdx = c.getColumnIndex(OpenableColumns.SIZE)
                if (sizeIdx >= 0 && !c.isNull(sizeIdx)) knownSize = c.getLong(sizeIdx)
            }
        }
    } catch (_: Exception) {}

    if (knownSize < 0L) {
        try {
            resolver.openAssetFileDescriptor(uri, "r")?.use { afd ->
                if (afd.length > 0L) knownSize = afd.length
            }
        } catch (_: Exception) {}
    }

    val resolvedMime = resolver.getType(uri) ?: mimeHint ?: "application/octet-stream"
    val name = SendNaming.resolveName(displayName, uri.lastPathSegment, resolvedMime)
    return ProbedUriMeta(name = name, mime = resolvedMime, sizeBytes = knownSize)
}

private data class StagedShelfFile(
    val name: String,
    val mime: String,
    val kind: String,
    val size: Long,
    val path: String,
)

private fun stageUriForShelf(ctx: Context, uri: Uri, mimeHint: String?): StagedShelfFile {
    val meta = probeUriMeta(ctx, uri, mimeHint)
    if (meta.sizeBytes > 0L && ShelfShareLimits.isFileTooLarge(meta.sizeBytes)) {
        throw ShelfFileTooLargeException(meta.name, meta.sizeBytes)
    }

    val dir = ShelfCache.stageDir(ctx)
    val needed = if (meta.sizeBytes > 0L) meta.sizeBytes else 0L
    val usable = dir.usableSpace
    if (usable > 0L && usable < needed + ShelfShareLimits.STAGE_FREE_RESERVE_BYTES) {
        throw IOException("Not enough free space on phone")
    }

    val kind = if (meta.mime.startsWith("image/", ignoreCase = true)) ShelfSync.KIND_IMAGE else ShelfSync.KIND_FILE
    val dest = File(dir, "${UUID.randomUUID()}.bin")
    val input = ctx.contentResolver.openInputStream(uri) ?: throw IOException("Couldn't read shared file")
    try {
        var written = 0L
        input.use { src ->
            dest.outputStream().buffered().use { out ->
                val buf = ByteArray(64 * 1024)
                while (true) {
                    val n = src.read(buf)
                    if (n < 0) break
                    written += n
                    if (ShelfShareLimits.isFileTooLarge(written)) {
                        throw ShelfFileTooLargeException(meta.name, maxOf(written, meta.sizeBytes))
                    }
                    out.write(buf, 0, n)
                }
            }
        }
        return StagedShelfFile(name = meta.name, mime = meta.mime, kind = kind, size = written, path = dest.absolutePath)
    } catch (e: Exception) {
        dest.delete()
        throw e
    }
}

@Composable
private fun AddToCategorySheetHost(
    uris: List<Uri>,
    mimeHint: String?,
    sharedText: String?,
    onOpenApp: () -> Unit,
    onDismiss: () -> Unit,
) {
    val ctx = androidx.compose.ui.platform.LocalContext.current
    val scope = rememberCoroutineScope()
    val col = CwTheme.colors

    var visible by remember { mutableStateOf(false) }
    var closing by remember { mutableStateOf(false) }
    var phase by remember { mutableStateOf<AddPhase>(AddPhase.Pick) }
    var categories by remember { mutableStateOf<List<ShelfCategory>>(emptyList()) }
    var itemCounts by remember { mutableStateOf<Map<String, Int>>(emptyMap()) }
    var newName by remember { mutableStateOf("") }

    fun closeSmoothly() {
        if (closing || phase is AddPhase.Saving || phase is AddPhase.QuickSending) return
        closing = true
        scope.launch {
            visible = false
            delay(180L)
            onDismiss()
        }
    }

    BackHandler { closeSmoothly() }

    LaunchedEffect(Unit) {
        visible = true
        if (SecureStore(ctx).loadPairing() == null) {
            phase = AddPhase.NotPaired
            return@LaunchedEffect
        }
        if (uris.isEmpty() && sharedText.isNullOrBlank()) {
            phase = AddPhase.Error("Nothing to add")
            return@LaunchedEffect
        }
        if (!sharedText.isNullOrBlank() && ShelfShareLimits.isTextTooLarge(sharedText)) {
            phase = AddPhase.TooLarge("Shared text", sharedText.toByteArray(Charsets.UTF_8).size.toLong())
            return@LaunchedEffect
        }
        val oversized = withContext(Dispatchers.IO) {
            if (uris.isNotEmpty()) {
                for (u in uris) {
                    val meta = probeUriMeta(ctx, u, mimeHint)
                    if (meta.sizeBytes > 0L && ShelfShareLimits.isFileTooLarge(meta.sizeBytes)) {
                        return@withContext meta
                    }
                }
            }
            val db = ShelfDb(ctx)
            val mirror = db.readEffectiveMirror()
            val recents = db.recentCategoryOrder()
            categories = mirror.categories.values.sortedWith(
                compareByDescending<ShelfCategory> { recents[it.id] ?: 0L }
                    .thenBy { it.order }
                    .thenBy { it.name.lowercase() },
            )
            itemCounts = mirror.items.values.groupingBy { it.category }.eachCount()
            null
        }
        if (oversized != null) {
            phase = AddPhase.TooLarge(oversized.name, oversized.sizeBytes)
        }
    }

    fun quickSendInstead() {
        phase = AddPhase.QuickSending
        scope.launch {
            val result = withContext(Dispatchers.IO) {
                val queue = SendQueue(ctx)
                var queued = 0
                try {
                    for (u in uris) {
                        queue.stageUri(ctx, u, mimeHint, SendDelivery.QUICK)
                        queued++
                    }
                    if (uris.isEmpty() && !sharedText.isNullOrBlank()) {
                        queue.stageText(sharedText, SendDelivery.QUICK)
                        queued++
                    }
                    if (queued > 0) SendScheduler.enqueueBackground(ctx)
                    val msg = if (Device.onLocalNetwork(ctx)) "Queued for Quick Send" else waitingForPc(Settings(ctx))
                    Result.success(msg)
                } catch (e: IOException) {
                    if (queued > 0) SendScheduler.enqueueBackground(ctx)
                    Result.failure(e)
                } catch (e: SecurityException) {
                    if (queued > 0) SendScheduler.enqueueBackground(ctx)
                    Result.failure(e)
                }
            }
            if (result.isSuccess) {
                Toast.makeText(ctx, result.getOrNull() ?: "Queued for Quick Send", Toast.LENGTH_SHORT).show()
                onDismiss()
            } else {
                phase = AddPhase.Error(result.exceptionOrNull()?.message ?: "Couldn't queue Quick Send")
            }
        }
    }

    fun submitToCategory(category: ShelfCategory? = null, newCategoryName: String = "") {
        val categoryName = category?.name ?: newCategoryName
        phase = AddPhase.Saving(categoryName)
        scope.launch {
            val result = withContext(Dispatchers.IO) {
                var enqueued = false
                try {
                    val db = ShelfDb(ctx)
                    val stagedFiles = if (uris.isNotEmpty()) {
                        // Stage & validate all URIs before inserting DB rows so a >50 MB item doesn't create an empty category.
                        val list = mutableListOf<StagedShelfFile>()
                        try {
                            for (u in uris) {
                                list += stageUriForShelf(ctx, u, mimeHint)
                            }
                            list
                        } catch (e: Exception) {
                            list.forEach { try { File(it.path).delete() } catch (_: Exception) {} }
                            throw e
                        }
                    } else {
                        emptyList()
                    }
                    val categoryId = category?.id ?: db.enqueueCreateCategory(categoryName, CollectionPalette.first().first)
                    if (stagedFiles.isNotEmpty()) {
                        for (staged in stagedFiles) {
                            db.enqueueAddFileItem(
                                categoryId = categoryId,
                                kind = staged.kind,
                                name = staged.name,
                                mime = staged.mime,
                                size = staged.size,
                                stagedPath = staged.path,
                            )
                        }
                        enqueued = true
                    } else if (!sharedText.isNullOrBlank()) {
                        if (ShelfShareLimits.isTextTooLarge(sharedText)) {
                            throw ShelfFileTooLargeException("Shared text", sharedText.toByteArray(Charsets.UTF_8).size.toLong())
                        }
                        val (kind, normalizedText) = ShelfSync.normalizeSharedText(sharedText)
                        db.enqueueAddTextItem(categoryId, kind, normalizedText)
                        enqueued = true
                    }
                    Result.success(Unit)
                } catch (e: ShelfFileTooLargeException) {
                    Result.failure(e)
                } catch (e: IOException) {
                    Result.failure(e)
                } catch (e: SecurityException) {
                    Result.failure(e)
                } finally {
                    if (enqueued) OutboxScheduler.checkSoon(ctx)
                }
            }
            if (result.isSuccess) {
                Toast.makeText(ctx, "Added to $categoryName", Toast.LENGTH_SHORT).show()
                onDismiss()
            } else {
                val err = result.exceptionOrNull()
                phase = if (err is ShelfFileTooLargeException) {
                    AddPhase.TooLarge(err.fileName, err.sizeBytes)
                } else {
                    AddPhase.Error(err?.message ?: "Couldn't add clip")
                }
            }
        }
    }

    val scrimAlpha by animateFloatAsState(
        targetValue = if (visible) 0.44f else 0f,
        animationSpec = tween(200, easing = FastOutSlowInEasing),
        label = "addScrim",
    )

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(Color.Black.copy(alpha = scrimAlpha))
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
            ) { closeSmoothly() },
        contentAlignment = Alignment.BottomCenter,
    ) {
        AnimatedVisibility(
            visible = visible,
            enter = slideInVertically(
                animationSpec = spring(dampingRatio = 0.86f, stiffness = 360f),
                initialOffsetY = { it / 2 },
            ) + fadeIn(tween(180)),
            exit = slideOutVertically(
                animationSpec = tween(180, easing = FastOutSlowInEasing),
                targetOffsetY = { it / 2 },
            ) + fadeOut(tween(150)),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp))
                    .background(col.sheetBg)
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null,
                        onClick = {},
                    )
                    .navigationBarsPadding()
                    .padding(horizontal = 20.dp, vertical = 14.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                Box(
                    modifier = Modifier
                        .align(Alignment.CenterHorizontally)
                        .width(34.dp)
                        .height(4.dp)
                        .clip(CircleShape)
                        .background(col.hairline),
                )

                when (val state = phase) {
                    AddPhase.Pick -> {
                        Text("Add to category", fontSize = 20.sp, fontWeight = FontWeight.Bold, color = col.ink1)
                        val preview = when {
                            uris.size > 1 -> "${uris.size} items selected"
                            uris.size == 1 -> SendNaming.shortDisplayName(uris.first().lastPathSegment ?: "Shared item", 36)
                            else -> sharedText.orEmpty().trim()
                        }
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(12.dp))
                                .background(col.bgCard)
                                .padding(12.dp),
                        ) {
                            Text(
                                text = preview,
                                fontSize = 13.5.sp,
                                color = col.ink2,
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        InsetCard(
                            modifier = Modifier.heightIn(max = 280.dp),
                        ) {
                            Column(Modifier.verticalScroll(rememberScrollState())) {
                                if (categories.isEmpty()) {
                                    Text(
                                        text = "No categories yet — create one below.",
                                        fontSize = 14.5.sp,
                                        color = col.ink2,
                                        modifier = Modifier.padding(16.dp),
                                    )
                                } else {
                                    categories.forEachIndexed { idx, cat ->
                                        if (idx > 0) Hairline(indent = 50.dp)
                                        val cnt = itemCounts[cat.id] ?: 0
                                        Row(
                                            modifier = Modifier
                                                .fillMaxWidth()
                                                .height(52.dp)
                                                .clickable { submitToCategory(cat) }
                                                .padding(horizontal = 16.dp),
                                            verticalAlignment = Alignment.CenterVertically,
                                            horizontalArrangement = Arrangement.spacedBy(14.dp),
                                        ) {
                                            FolderFilledIcon(parseHexColor(cat.color, col.blue), Modifier.size(20.dp))
                                            Text(
                                                text = cat.name,
                                                fontSize = 16.sp,
                                                color = col.ink1,
                                                maxLines = 1,
                                                overflow = TextOverflow.Ellipsis,
                                                modifier = Modifier.weight(1f),
                                            )
                                            if (cnt > 0) {
                                                Text(cnt.toString(), fontSize = 14.5.sp, color = col.ink2)
                                            }
                                            ChevronIcon(col.ink3, Modifier.size(12.dp))
                                        }
                                    }
                                }
                                Hairline(indent = 50.dp)
                                Row(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .height(50.dp)
                                        .clickable { phase = AddPhase.Creating }
                                        .padding(horizontal = 16.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(14.dp),
                                ) {
                                    PlusIcon(col.blue, Modifier.size(15.dp))
                                    Text("New category", fontSize = 15.5.sp, fontWeight = FontWeight.Medium, color = col.blue)
                                }
                            }
                        }
                    }

                    AddPhase.Creating -> {
                        Text("New category", fontSize = 20.sp, fontWeight = FontWeight.Bold, color = col.ink1)
                        OutlinedTextField(
                            value = newName,
                            onValueChange = { newName = it },
                            singleLine = true,
                            placeholder = { Text("Category name", color = col.ink3) },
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
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            PillSecondaryButton(
                                text = "Back",
                                onClick = { phase = AddPhase.Pick },
                                modifier = Modifier.weight(1f),
                            )
                            PillPrimaryButton(
                                text = "Create & Add",
                                enabled = newName.trim().isNotEmpty(),
                                onClick = {
                                    submitToCategory(newCategoryName = newName.trim())
                                },
                                modifier = Modifier.weight(1f),
                            )
                        }
                    }

                    is AddPhase.Saving -> {
                        Column(
                            modifier = Modifier.fillMaxWidth().padding(vertical = 22.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(14.dp),
                        ) {
                            CircularProgressIndicator(color = col.blue, strokeWidth = 2.5.dp, modifier = Modifier.size(36.dp))
                            Text("Adding to ${state.categoryName}…", fontSize = 17.sp, fontWeight = FontWeight.SemiBold, color = col.ink1)
                        }
                    }

                    AddPhase.QuickSending -> {
                        Column(
                            modifier = Modifier.fillMaxWidth().padding(vertical = 22.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(14.dp),
                        ) {
                            CircularProgressIndicator(color = col.blue, strokeWidth = 2.5.dp, modifier = Modifier.size(36.dp))
                            Text("Queueing Quick Send…", fontSize = 17.sp, fontWeight = FontWeight.SemiBold, color = col.ink1)
                        }
                    }

                    is AddPhase.TooLarge -> {
                        Column(
                            modifier = Modifier.fillMaxWidth().padding(vertical = 10.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            Text("Too large for a category", fontSize = 19.sp, fontWeight = FontWeight.SemiBold, color = col.amber)
                            Text(
                                text = "“${SendNaming.shortDisplayName(state.fileName, 34)}” (${formatBytes(state.sizeBytes)}) exceeds the 50 MB limit for categories. Quick Send sends larger files straight to your PC.",
                                fontSize = 14.sp,
                                lineHeight = 20.sp,
                                color = col.ink2,
                                textAlign = TextAlign.Center,
                            )
                            PillPrimaryButton(
                                text = "Quick Send to PC instead",
                                onClick = { quickSendInstead() },
                                modifier = Modifier.fillMaxWidth(),
                            )
                            PillSecondaryButton(
                                text = "Cancel",
                                onClick = { closeSmoothly() },
                                modifier = Modifier.fillMaxWidth(),
                            )
                        }
                    }

                    AddPhase.NotPaired -> {
                        Column(
                            modifier = Modifier.fillMaxWidth().padding(vertical = 12.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            Text("Not paired", fontSize = 19.sp, fontWeight = FontWeight.SemiBold, color = col.ink1)
                            Text("Open Slipstream to pair your PC first.", fontSize = 14.sp, color = col.ink2)
                            PillPrimaryButton("Open Slipstream", onClick = onOpenApp, modifier = Modifier.fillMaxWidth())
                        }
                    }

                    is AddPhase.Error -> {
                        Column(
                            modifier = Modifier.fillMaxWidth().padding(vertical = 12.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            Text("Couldn't add clip", fontSize = 19.sp, fontWeight = FontWeight.SemiBold, color = col.red)
                            Text(state.message, fontSize = 14.sp, color = col.ink2, textAlign = TextAlign.Center)
                            PillSecondaryButton("Close", onClick = { closeSmoothly() }, modifier = Modifier.fillMaxWidth())
                        }
                    }
                }

                Spacer(Modifier.height(6.dp))
            }
        }
    }
}
