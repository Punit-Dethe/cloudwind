package dev.cloudwind.app

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.provider.OpenableColumns
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.scaleOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.isSystemInDarkTheme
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
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.ui.CheckSmallIcon
import dev.cloudwind.app.ui.ChevronIcon
import dev.cloudwind.app.ui.ClockTabIcon
import dev.cloudwind.app.ui.CloudwindDesignTheme
import dev.cloudwind.app.ui.CollectionPalette
import dev.cloudwind.app.ui.CwTheme
import dev.cloudwind.app.ui.FolderFilledIcon
import dev.cloudwind.app.ui.Hairline
import dev.cloudwind.app.ui.InsetCard
import dev.cloudwind.app.ui.PillPrimaryButton
import dev.cloudwind.app.ui.PillSecondaryButton
import dev.cloudwind.app.ui.PlusIcon
import dev.cloudwind.app.ui.ReceiveTrayIcon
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

/**
 * Calm bottom sheet invoked by Android's Share sheet via:
 *  - `AddToCloudwindAlias` ("Add to Cloudwind" → collection picker → queued two-way shelf add)
 *  - `SaveToPcAlias`       ("Save to PC")
 *  - `QuickSendAlias`      ("Quick Send")
 */
class SendToPcActivity : ComponentActivity() {
    @Volatile
    private var handOffToBackground = false

    @Volatile
    private var transferSettled = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val isAddToCloudwind = intent?.component?.className?.endsWith("AddToCloudwindAlias") == true
        val delivery = SendDelivery.fromComponentName(intent?.component?.className)
        val uris = intent?.let(SendQueue::extractUris).orEmpty()
        val mimeHint = intent?.type
        val sharedText = if (uris.isEmpty()) intent?.getStringExtra(Intent.EXTRA_TEXT)?.takeIf { it.isNotBlank() } else null
        val useDark = Settings(applicationContext).darkTheme

        setContent {
            CloudwindDesignTheme(dark = useDark) {
                if (isAddToCloudwind) {
                    AddToCloudwindSheetHost(
                        uris = uris,
                        mimeHint = mimeHint,
                        sharedText = sharedText,
                        onOpenApp = {
                            transferSettled = true
                            startActivity(Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                            finish()
                        },
                        onDismiss = {
                            transferSettled = true
                            finish()
                            @Suppress("DEPRECATION")
                            overridePendingTransition(0, 0)
                        },
                    )
                } else {
                    SendSheetHost(
                        delivery = delivery,
                        uris = uris,
                        mimeHint = mimeHint,
                        sharedText = sharedText,
                        shouldStop = { handOffToBackground },
                        onSettled = { transferSettled = true },
                        onBackground = {
                            handOffToBackground = true
                            SendScheduler.enqueueBackground(applicationContext)
                            finish()
                            @Suppress("DEPRECATION")
                            overridePendingTransition(0, 0)
                        },
                        onOpenApp = {
                            transferSettled = true
                            startActivity(Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                            finish()
                        },
                        onDismiss = {
                            transferSettled = true
                            finish()
                            @Suppress("DEPRECATION")
                            overridePendingTransition(0, 0)
                        },
                    )
                }
            }
        }
    }

    override fun onDestroy() {
        super.onDestroy()
        if (!isChangingConfigurations && !transferSettled && !handOffToBackground) {
            handOffToBackground = true
            if (SendQueue(applicationContext).list().isNotEmpty()) {
                SendScheduler.enqueueBackground(applicationContext)
            }
        }
    }
}

private sealed interface SheetPhase {
    data object Preparing : SheetPhase
    data class Sending(val caption: String) : SheetPhase
    data class Done(val title: String, val caption: String, val isDirect: Boolean) : SheetPhase
    data class Queued(val caption: String) : SheetPhase
    data object NotPaired : SheetPhase
    data class Error(val message: String) : SheetPhase
}

@Composable
private fun SendSheetHost(
    delivery: SendDelivery,
    uris: List<android.net.Uri>,
    mimeHint: String?,
    sharedText: String?,
    shouldStop: () -> Boolean,
    onSettled: () -> Unit,
    onBackground: () -> Unit,
    onOpenApp: () -> Unit,
    onDismiss: () -> Unit,
) {
    val ctx = androidx.compose.ui.platform.LocalContext.current
    val scope = rememberCoroutineScope()
    var visible by remember { mutableStateOf(false) }
    var closing by remember { mutableStateOf(false) }
    var phase by remember { mutableStateOf<SheetPhase>(SheetPhase.Preparing) }
    var attempt by remember { mutableStateOf(0) }
    var stagedIds by remember { mutableStateOf<Set<String>>(emptySet()) }

    fun closeSmoothly(handOff: Boolean = false) {
        if (closing) return
        closing = true
        scope.launch {
            visible = false
            delay(200L)
            if (handOff) onBackground() else onDismiss()
        }
    }

    BackHandler {
        closeSmoothly(handOff = phase is SheetPhase.Preparing || phase is SheetPhase.Sending)
    }

    LaunchedEffect(Unit) {
        visible = true
    }

    LaunchedEffect(attempt) {
        if (SecureStore(ctx).loadPairing() == null) {
            phase = SheetPhase.NotPaired
            onSettled()
            return@LaunchedEffect
        }
        if (uris.isEmpty() && sharedText.isNullOrBlank()) {
            phase = SheetPhase.Error("Nothing to send")
            onSettled()
            return@LaunchedEffect
        }

        val queue = SendQueue(ctx)
        val jobs = withContext(Dispatchers.IO) {
            if (stagedIds.isNotEmpty()) {
                queue.list().filter { it.id in stagedIds }
            } else {
                val staged = mutableListOf<SendJob>()
                try {
                    if (uris.isNotEmpty()) {
                        for (u in uris) staged += queue.stageUri(ctx, u, mimeHint, delivery)
                    } else if (!sharedText.isNullOrBlank()) {
                        staged += queue.stageText(sharedText, delivery)
                    }
                    staged
                } catch (e: Exception) {
                    phase = SheetPhase.Error(e.message ?: "Couldn't read file")
                    emptyList()
                }
            }
        }
        if (jobs.isEmpty()) {
            if (stagedIds.isEmpty()) onSettled()
            return@LaunchedEffect
        }
        stagedIds = jobs.map { it.id }.toSet()

        val names = jobs.map { it.name }
        val totalBytes = jobs.sumOf { it.size }
        val baseCaption = if (names.size == 1) {
            "${SendNaming.shortDisplayName(names.first())} · ${formatBytes(totalBytes)}"
        } else {
            "${names.size} files · ${formatBytes(totalBytes)}"
        }
        phase = SheetPhase.Sending(baseCaption)

        val result = withContext(Dispatchers.IO) {
            SendRunner(ctx).sendJobs(
                onlyIds = stagedIds,
                onProgress = { i, total, _, _ ->
                    if (total > 1) {
                        phase = SheetPhase.Sending("File ${i + 1} of $total · ${formatBytes(totalBytes)}")
                    }
                },
                shouldStop = shouldStop,
            )
        }

        if (shouldStop()) return@LaunchedEffect

        phase = when (result) {
            SendRunner.Result.NotPaired -> {
                onSettled()
                SheetPhase.NotPaired
            }
            is SendRunner.Result.Sent -> {
                val pcLabel = Settings(ctx).pcName ?: "PC"
                val viaDirect = result.directCount > 0 && result.cloudCount == 0
                val title = when {
                    viaDirect && delivery == SendDelivery.QUICK -> "Quick Sent"
                    viaDirect -> "Saved to $pcLabel"
                    else -> "Sent via Cloud"
                }
                val caption = when {
                    viaDirect && delivery == SendDelivery.QUICK -> "Temporary on $pcLabel"
                    viaDirect -> "In Received folder"
                    else -> "Arrives when $pcLabel is on"
                }
                if (result.remaining > 0) SendScheduler.enqueueBackground(ctx)
                // The PC was just reachable: pick up anything its shelf queued for this phone.
                if (result.directCount > 0) OutboxScheduler.checkSoon(ctx)
                onSettled()
                SheetPhase.Done(title, caption, viaDirect)
            }
            is SendRunner.Result.QueuedOffline -> {
                SendScheduler.enqueueBackground(ctx)
                onSettled()
                SheetPhase.Queued("Sends automatically when online")
            }
            is SendRunner.Result.Failed -> {
                if (queue.list().none { it.id in stagedIds }) onSettled()
                SheetPhase.Error(result.message)
            }
        }

        if (phase is SheetPhase.Done) {
            val done = phase as SheetPhase.Done
            delay(if (done.isDirect) 1050L else 1450L)
            visible = false
            delay(200L)
            onDismiss()
        }
    }

    val col = CwTheme.colors
    val accent = if (delivery == SendDelivery.QUICK) col.amberSolid else col.blue
    val accentTint = if (delivery == SendDelivery.QUICK) col.amberTint else col.blueTint

    val scrimAlpha by animateFloatAsState(
        targetValue = if (visible) 0.34f else 0f,
        animationSpec = tween(220, easing = FastOutSlowInEasing),
        label = "scrim",
    )

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(Color.Black.copy(alpha = scrimAlpha))
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
            ) {
                closeSmoothly(handOff = phase is SheetPhase.Preparing || phase is SheetPhase.Sending)
            },
        contentAlignment = Alignment.BottomCenter,
    ) {
        AnimatedVisibility(
            visible = visible,
            enter = slideInVertically(
                animationSpec = spring(dampingRatio = 0.86f, stiffness = 360f),
                initialOffsetY = { it / 2 },
            ) + fadeIn(tween(180)),
            exit = slideOutVertically(
                animationSpec = tween(190, easing = FastOutSlowInEasing),
                targetOffsetY = { it / 2 },
            ) + fadeOut(tween(160)),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp))
                    .background(col.bgCard)
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null,
                        onClick = {},
                    )
                    .navigationBarsPadding()
                    .padding(horizontal = 24.dp, vertical = 14.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                // Subtle handle
                Box(
                    modifier = Modifier
                        .width(34.dp)
                        .height(4.dp)
                        .clip(CircleShape)
                        .background(col.hairline),
                )

                Spacer(Modifier.height(26.dp))

                // Centered animated emblem (68dp)
                AnimatedContent(
                    targetState = phase,
                    transitionSpec = {
                        (fadeIn(tween(220)) + scaleIn(
                            initialScale = 0.88f,
                            animationSpec = spring(dampingRatio = 0.72f, stiffness = 420f),
                        )) togetherWith (fadeOut(tween(140)) + scaleOut(targetScale = 0.92f, animationSpec = tween(140)))
                    },
                    contentKey = { p ->
                        when (p) {
                            SheetPhase.Preparing, is SheetPhase.Sending -> "sending"
                            is SheetPhase.Done -> "done-${p.isDirect}"
                            is SheetPhase.Queued -> "queued"
                            SheetPhase.NotPaired -> "unpaired"
                            is SheetPhase.Error -> "error"
                        }
                    },
                    label = "emblem",
                ) { state ->
                    when (state) {
                        SheetPhase.Preparing, is SheetPhase.Sending -> {
                            Box(Modifier.size(68.dp), contentAlignment = Alignment.Center) {
                                Box(
                                    modifier = Modifier
                                        .size(56.dp)
                                        .clip(CircleShape)
                                        .background(accentTint),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    if (delivery == SendDelivery.QUICK) {
                                        ClockTabIcon(accent, Modifier.size(24.dp))
                                    } else {
                                        ReceiveTrayIcon(accent, Modifier.size(24.dp))
                                    }
                                }
                                CircularProgressIndicator(
                                    modifier = Modifier.size(68.dp),
                                    strokeWidth = 2.5.dp,
                                    color = accent,
                                    trackColor = col.trackBar,
                                    strokeCap = StrokeCap.Round,
                                )
                            }
                        }

                        is SheetPhase.Done -> {
                            Box(
                                modifier = Modifier
                                    .size(64.dp)
                                    .clip(CircleShape)
                                    .background(if (state.isDirect) col.greenSolid else col.blue),
                                contentAlignment = Alignment.Center,
                            ) {
                                CheckSmallIcon(Color.White, Modifier.size(28.dp))
                            }
                        }

                        is SheetPhase.Queued -> {
                            Box(
                                modifier = Modifier
                                    .size(64.dp)
                                    .clip(CircleShape)
                                    .background(col.amberTint),
                                contentAlignment = Alignment.Center,
                            ) {
                                ClockTabIcon(col.amberSolid, Modifier.size(26.dp))
                            }
                        }

                        SheetPhase.NotPaired -> {
                            Box(
                                modifier = Modifier
                                    .size(64.dp)
                                    .clip(CircleShape)
                                    .background(accentTint),
                                contentAlignment = Alignment.Center,
                            ) {
                                ReceiveTrayIcon(accent, Modifier.size(26.dp))
                            }
                        }

                        is SheetPhase.Error -> {
                            Box(
                                modifier = Modifier
                                    .size(64.dp)
                                    .clip(CircleShape)
                                    .background(col.redTint),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text("!", fontSize = 26.sp, fontWeight = FontWeight.SemiBold, color = col.red)
                            }
                        }
                    }
                }

                Spacer(Modifier.height(18.dp))

                // Centered animated title + single capped caption
                AnimatedContent(
                    targetState = phase,
                    transitionSpec = {
                        fadeIn(tween(200)) togetherWith fadeOut(tween(120))
                    },
                    label = "copy",
                ) { state ->
                    val pcLabel = remember { Settings(ctx).pcName ?: "PC" }
                    val (title, caption, titleColor) = when (state) {
                        SheetPhase.Preparing -> Triple(
                            if (delivery == SendDelivery.QUICK) "Quick Sending" else "Sending to $pcLabel",
                            "Preparing…",
                            col.ink1,
                        )
                        is SheetPhase.Sending -> Triple(
                            if (delivery == SendDelivery.QUICK) "Quick Sending" else "Sending to $pcLabel",
                            state.caption,
                            col.ink1,
                        )
                        is SheetPhase.Done -> Triple(state.title, state.caption, col.ink1)
                        is SheetPhase.Queued -> Triple("Queued", state.caption, col.ink1)
                        SheetPhase.NotPaired -> Triple("Not paired", "Open Cloudwind to pair your PC", col.ink1)
                        is SheetPhase.Error -> Triple("Couldn't send", state.message, col.red)
                    }

                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 8.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = title,
                            fontSize = 20.sp,
                            fontWeight = FontWeight.SemiBold,
                            letterSpacing = (-0.4).sp,
                            color = titleColor,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            textAlign = TextAlign.Center,
                        )
                        Text(
                            text = caption,
                            fontSize = 14.sp,
                            color = col.ink2,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            textAlign = TextAlign.Center,
                        )
                    }
                }

                Spacer(Modifier.height(26.dp))

                // Calm bottom slot (keeps balanced sheet height across states)
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(48.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    when (phase) {
                        SheetPhase.Preparing, is SheetPhase.Sending -> {
                            PillSecondaryButton(
                                text = "Send in Background",
                                onClick = { closeSmoothly(handOff = true) },
                                modifier = Modifier.fillMaxWidth(),
                            )
                        }
                        is SheetPhase.Queued -> {
                            PillPrimaryButton(
                                text = "Done",
                                onClick = { closeSmoothly() },
                                modifier = Modifier.fillMaxWidth(),
                            )
                        }
                        SheetPhase.NotPaired -> {
                            PillPrimaryButton(
                                text = "Open Cloudwind",
                                onClick = onOpenApp,
                                modifier = Modifier.fillMaxWidth(),
                            )
                        }
                        is SheetPhase.Error -> {
                            if (stagedIds.isNotEmpty()) {
                                PillPrimaryButton(
                                    text = "Try Again",
                                    onClick = { attempt++ },
                                    modifier = Modifier.fillMaxWidth(),
                                )
                            } else {
                                PillSecondaryButton(
                                    text = "Close",
                                    onClick = { closeSmoothly() },
                                    modifier = Modifier.fillMaxWidth(),
                                )
                            }
                        }
                        is SheetPhase.Done -> Unit
                    }
                }

                Spacer(Modifier.height(8.dp))
            }
        }
    }
}

// ==================== "Add to Cloudwind" Share Sheet Flow ====================

private sealed interface AddPhase {
    data object Pick : AddPhase
    data object Creating : AddPhase
    data class Saving(val categoryName: String) : AddPhase
    data class Done(val title: String, val caption: String, val syncedNow: Boolean) : AddPhase
    data object NotPaired : AddPhase
    data class Error(val message: String) : AddPhase
}

private data class StagedShelfFile(
    val name: String,
    val mime: String,
    val kind: String,
    val size: Long,
    val path: String,
)

private fun stageUriForShelf(ctx: Context, uri: Uri, mimeHint: String?): StagedShelfFile {
    val resolver = ctx.contentResolver
    var displayName: String? = null
    try {
        resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst()) {
                val idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (idx >= 0) displayName = c.getString(idx)
            }
        }
    } catch (_: Exception) {}

    val resolvedMime = resolver.getType(uri) ?: mimeHint ?: "application/octet-stream"
    val name = SendNaming.resolveName(displayName, uri.lastPathSegment, resolvedMime)
    val kind = if (resolvedMime.startsWith("image/", ignoreCase = true)) ShelfSync.KIND_IMAGE else ShelfSync.KIND_FILE
    val dir = ShelfCache.stageDir(ctx)
    val dest = File(dir, "${UUID.randomUUID()}.bin")
    val input = resolver.openInputStream(uri) ?: throw IOException("Couldn't read shared file")
    input.use { src ->
        dest.outputStream().buffered().use { out -> src.copyTo(out, 64 * 1024) }
    }
    return StagedShelfFile(name = name, mime = resolvedMime, kind = kind, size = dest.length(), path = dest.absolutePath)
}

@Composable
private fun AddToCloudwindSheetHost(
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
        if (closing) return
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
        withContext(Dispatchers.IO) {
            val db = ShelfDb(ctx)
            val mirror = db.readEffectiveMirror()
            val recents = db.recentCategoryOrder()
            categories = mirror.categories.values.sortedWith(
                compareByDescending<ShelfCategory> { recents[it.id] ?: 0L }
                    .thenBy { it.order }
                    .thenBy { it.name.lowercase() },
            )
            itemCounts = mirror.items.values.groupingBy { it.category }.eachCount()
        }
    }

    fun submitToCategory(categoryId: String, categoryName: String) {
        phase = AddPhase.Saving(categoryName)
        scope.launch {
            val result = withContext(Dispatchers.IO) {
                try {
                    val db = ShelfDb(ctx)
                    if (uris.isNotEmpty()) {
                        for (u in uris) {
                            val staged = stageUriForShelf(ctx, u, mimeHint)
                            db.enqueueAddFileItem(
                                categoryId = categoryId,
                                kind = staged.kind,
                                name = staged.name,
                                mime = staged.mime,
                                size = staged.size,
                                stagedPath = staged.path,
                            )
                        }
                    } else if (!sharedText.isNullOrBlank()) {
                        val kind = ShelfSync.classifyTextKind(sharedText)
                        db.enqueueAddTextItem(categoryId, kind, sharedText)
                    }
                    val replay = ShelfSyncManager(ctx).replayPendingNow()
                    if (replay.revoked) {
                        val pc = Settings(ctx).revokedPcName ?: "your PC"
                        return@withContext Result.failure(IllegalStateException("This phone was unpaired from $pc. Open Cloudwind to pair again."))
                    }
                    if (replay.remaining > 0) OutboxScheduler.checkSoon(ctx)
                    Result.success(replay.remaining == 0)
                } catch (e: Exception) {
                    Result.failure(e)
                }
            }
            if (result.isSuccess) {
                val pcLabel = Settings(ctx).pcName ?: "your PC"
                val synced = result.getOrDefault(false)
                phase = AddPhase.Done(
                    title = if (synced) "Added to $categoryName" else "Queued for $categoryName",
                    caption = if (synced) "Synced with $pcLabel" else "Will sync when on home Wi-Fi",
                    syncedNow = synced,
                )
                delay(if (synced) 1000L else 1400L)
                closeSmoothly()
            } else {
                phase = AddPhase.Error(result.exceptionOrNull()?.message ?: "Couldn't add clip")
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
                        Text("Add to Cloudwind", fontSize = 20.sp, fontWeight = FontWeight.Bold, color = col.ink1)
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
                                        text = "No collections yet — create one below.",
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
                                                .clickable { submitToCategory(cat.id, cat.name) }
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
                                    Text("New Collection", fontSize = 15.5.sp, fontWeight = FontWeight.Medium, color = col.blue)
                                }
                            }
                        }
                    }

                    AddPhase.Creating -> {
                        Text("New Collection", fontSize = 20.sp, fontWeight = FontWeight.Bold, color = col.ink1)
                        OutlinedTextField(
                            value = newName,
                            onValueChange = { newName = it },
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
                                    val clean = newName.trim()
                                    scope.launch {
                                        val tempId = withContext(Dispatchers.IO) {
                                            ShelfDb(ctx).enqueueCreateCategory(clean, CollectionPalette.first().first)
                                        }
                                        submitToCategory(tempId, clean)
                                    }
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

                    is AddPhase.Done -> {
                        Column(
                            modifier = Modifier.fillMaxWidth().padding(vertical = 20.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(56.dp)
                                    .clip(CircleShape)
                                    .background(if (state.syncedNow) col.greenSolid else col.amberSolid),
                                contentAlignment = Alignment.Center,
                            ) {
                                CheckSmallIcon(Color.White, Modifier.size(26.dp))
                            }
                            Text(state.title, fontSize = 19.sp, fontWeight = FontWeight.SemiBold, color = col.ink1, textAlign = TextAlign.Center)
                            Text(state.caption, fontSize = 14.sp, color = col.ink2, textAlign = TextAlign.Center)
                        }
                    }

                    AddPhase.NotPaired -> {
                        Column(
                            modifier = Modifier.fillMaxWidth().padding(vertical = 12.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            Text("Not paired", fontSize = 19.sp, fontWeight = FontWeight.SemiBold, color = col.ink1)
                            Text("Open Cloudwind to pair your PC first.", fontSize = 14.sp, color = col.ink2)
                            PillPrimaryButton("Open Cloudwind", onClick = onOpenApp, modifier = Modifier.fillMaxWidth())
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
