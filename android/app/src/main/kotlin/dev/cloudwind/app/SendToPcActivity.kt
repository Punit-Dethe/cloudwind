package dev.cloudwind.app

import android.content.Intent
import android.os.Bundle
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
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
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
import dev.cloudwind.app.ui.ClockTabIcon
import dev.cloudwind.app.ui.CloudwindDesignTheme
import dev.cloudwind.app.ui.CwTheme
import dev.cloudwind.app.ui.PillPrimaryButton
import dev.cloudwind.app.ui.PillSecondaryButton
import dev.cloudwind.app.ui.ReceiveTrayIcon
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Calm, centered bottom sheet invoked by Android's Share sheet via:
 *  - `SaveToPcAlias`  ("Save to PC")
 *  - `QuickSendAlias` ("Quick Send")
 */
class SendToPcActivity : ComponentActivity() {
    @Volatile
    private var handOffToBackground = false

    @Volatile
    private var transferSettled = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val delivery = SendDelivery.fromComponentName(intent?.component?.className)
        val uris = intent?.let(SendQueue::extractUris).orEmpty()
        val mimeHint = intent?.type
        val sharedText = if (uris.isEmpty()) intent?.getStringExtra(Intent.EXTRA_TEXT)?.takeIf { it.isNotBlank() } else null

        setContent {
            CloudwindDesignTheme(dark = isSystemInDarkTheme()) {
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
                val viaDirect = result.directCount > 0 && result.cloudCount == 0
                val title = when {
                    viaDirect && delivery == SendDelivery.QUICK -> "Quick Sent"
                    viaDirect -> "Saved to PC"
                    else -> "Sent via Cloud"
                }
                val caption = when {
                    viaDirect && delivery == SendDelivery.QUICK -> "Temporary on PC"
                    viaDirect -> "In Received folder"
                    else -> "Arrives when PC is on"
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
                    val (title, caption, titleColor) = when (state) {
                        SheetPhase.Preparing -> Triple(
                            if (delivery == SendDelivery.QUICK) "Quick Sending" else "Sending to PC",
                            "Preparing…",
                            col.ink1,
                        )
                        is SheetPhase.Sending -> Triple(
                            if (delivery == SendDelivery.QUICK) "Quick Sending" else "Sending to PC",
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
