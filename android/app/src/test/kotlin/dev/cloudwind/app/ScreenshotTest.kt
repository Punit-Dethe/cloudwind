package dev.cloudwind.app

import app.cash.paparazzi.DeviceConfig
import app.cash.paparazzi.Paparazzi
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.Surface
import androidx.compose.ui.Modifier
import androidx.compose.foundation.layout.padding
import androidx.compose.ui.unit.dp
import org.junit.Rule
import org.junit.Test

/** Renders the real screens with sample data to PNGs (no phone needed). Run: ./gradlew :app:recordPaparazziDebug */
class ScreenshotTest {
    @get:Rule
    val paparazzi = Paparazzi(
        // Standard phone viewport so the floating pill tab bar anchors naturally at the bottom.
        deviceConfig = DeviceConfig.PIXEL_5,
        theme = "android:Theme.Material.Light.NoActionBar",
    )

    private val now = 1_795_800_000L

    @Test
    fun pairing() = paparazzi.snapshot {
        CloudwindTheme(dark = false, dynamic = false) { Surface(Modifier.fillMaxSize()) { PairingScreen(UiState(), {}, {}) } }
    }

    @Test
    fun from_pc_card() = paparazzi.snapshot {
        val items = listOf(
            ReceivedEntry("1".repeat(32), "link", "https://example.com/recipes/pasta", "https://example.com/recipes/pasta", at = now - 40),
            ReceivedEntry("2".repeat(32), "file", "Boarding pass.pdf", null, "content://media/external/downloads/7", "application/pdf", 182_000, now - 600),
            ReceivedEntry("3".repeat(32), "text", "Wi-Fi password for the guest network is on the fridge", "Wi-Fi password for the guest network is on the fridge", at = now - 7200),
        )
        CloudwindTheme(dark = false, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                androidx.compose.foundation.layout.Column(Modifier.padding(16.dp)) {
                    dev.cloudwind.app.ui.FromPcCard(UiState(nowSecs = now, fromPc = items, notificationsOn = false), HomeActions())
                }
            }
        }
    }

    private fun sampleShelfState(): UiState {
        val nowMs = now * 1000L
        val categories = listOf(
            dev.cloudwind.core.ShelfCategory("c1", "Assets", "#30D158", 0, nowMs - 60_000L),
            dev.cloudwind.core.ShelfCategory("c2", "Email templates", "#FF375F", 1, nowMs - 120_000L),
            dev.cloudwind.core.ShelfCategory("c3", "Colors", "#0A84FF", 2, nowMs - 180_000L),
            dev.cloudwind.core.ShelfCategory("c4", "Snippets", "#FF9F0A", 3, nowMs - 240_000L),
        )
        val items = listOf(
            dev.cloudwind.core.ShelfItem(
                id = "i1", category = "c2", kind = "text",
                text = "Hi {name},\n\nJust following up on our call earlier today — let me know if those notes look good.",
                size = 92, favorite = true, source = "Chrome", created = nowMs - 120_000L, updated = nowMs - 120_000L,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "i2", category = "c4", kind = "code",
                text = "fun lanAuthToken(key: ByteArray): String {\n  val mac = Mac.getInstance(\"HmacSHA256\")\n  return hex(mac.doFinal())\n}",
                size = 114, favorite = false, source = "VS Code", created = nowMs - 300_000L, updated = nowMs - 300_000L,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "i3", category = "c1", kind = "image",
                name = "dynamic-portrait.png", mime = "image/png", size = 430_000,
                favorite = false, source = "Finder", created = nowMs - 600_000L, updated = nowMs - 600_000L, has_file = true, has_thumb = false,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "i4", category = "c3", kind = "color",
                color = "#9DDB46", text = "#9DDB46", size = 7,
                favorite = true, source = "Figma", created = nowMs - 900_000L, updated = nowMs - 900_000L,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "i5", category = "c1", kind = "link",
                title = "Cloudwind Local Transfer Guide", url = "https://cloudwind.dev/lan-sync", text = "https://cloudwind.dev/lan-sync",
                size = 30, favorite = false, source = "Firefox", created = nowMs - 1_800_000L, updated = nowMs - 1_800_000L,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "i6", category = "c1", kind = "file",
                name = "Q4-Release-Checklist.pdf", mime = "application/pdf", size = 1_450_000,
                favorite = false, source = "Explorer", created = nowMs - 3_600_000L, updated = nowMs - 3_600_000L, has_file = true,
            ),
        )
        return UiState(
            loaded = true,
            paired = true,
            pcOnNetwork = true,
            pcHost = "192.168.1.42",
            nowSecs = now,
            fromPc = listOf(
                ReceivedEntry("1".repeat(32), "link", "https://example.com/notes", "https://example.com/notes", at = now - 60),
                ReceivedEntry("2".repeat(32), "file", "invoice.pdf", null, "content://media/external/downloads/1", "application/pdf", 94_000, now - 600),
            ),
            shelfCategories = categories,
            shelfItems = items,
            shelfLastSyncedAtMs = nowMs - 30_000L,
            deviceName = "Pixel 8 Pro",
            darkTheme = true,
        )
    }

    @Test
    fun shelf_home_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                dev.cloudwind.app.ui.ShelfHomeScreen(
                    ui = sampleShelfState(),
                    onOpenClips = {},
                    onNewCollection = {},
                    onEditCollection = {},
                    onOpenSettings = {},
                    onSyncNow = {},
                )
            }
        }
    }

    @Test
    fun shelf_home_disconnected_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                dev.cloudwind.app.ui.ShelfHomeScreen(
                    ui = sampleShelfState().copy(
                        pcOnNetwork = false,
                        pcName = "Studio PC",
                        shelfLastSyncedAtMs = now * 1000L - 86_400_000L,
                    ),
                    onOpenClips = {},
                    onNewCollection = {},
                    onEditCollection = {},
                    onOpenSettings = {},
                    onSyncNow = {},
                )
            }
        }
    }

    @Test
    fun connection_status_popover_connected_dark() = paparazzi.snapshot {
        val nowMs = now * 1000L
        val state = sampleShelfState().copy(
            pcOnNetwork = true,
            pcName = "Studio PC",
            shelfLastSyncedAtMs = nowMs - 60_000L,
        )
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize(), color = dev.cloudwind.app.ui.CwTheme.colors.bgApp) {
                androidx.compose.foundation.layout.Box(Modifier.padding(16.dp)) {
                    dev.cloudwind.app.ui.ConnectionStatusPopoverCard(
                        model = dev.cloudwind.app.ui.connectionPopoverModel(
                            ui = state,
                            nowMs = nowMs,
                            zoneId = java.time.ZoneId.of("UTC"),
                            locale = java.util.Locale.US,
                        ),
                        onAction = {},
                    )
                }
            }
        }
    }

    @Test
    fun connection_status_popover_disconnected_dark() = paparazzi.snapshot {
        val nowMs = now * 1000L
        val state = sampleShelfState().copy(
            pcOnNetwork = false,
            pcName = "Studio PC",
            shelfLastSyncedAtMs = nowMs - 86_400_000L,
        )
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize(), color = dev.cloudwind.app.ui.CwTheme.colors.bgApp) {
                androidx.compose.foundation.layout.Box(Modifier.padding(16.dp)) {
                    dev.cloudwind.app.ui.ConnectionStatusPopoverCard(
                        model = dev.cloudwind.app.ui.connectionPopoverModel(
                            ui = state,
                            nowMs = nowMs,
                            zoneId = java.time.ZoneId.of("UTC"),
                            locale = java.util.Locale.US,
                        ),
                        onAction = {},
                    )
                }
            }
        }
    }

    @Test
    fun clips_grid_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                dev.cloudwind.app.ui.ClipsGridScreen(
                    ui = sampleShelfState(),
                    filter = dev.cloudwind.app.ui.ClipsFilter.All,
                    homeActions = HomeActions(),
                    onBack = {},
                    onSelectClip = {},
                    onRequestThumb = {},
                )
            }
        }
    }

    @Test
    fun clip_detail_dark() = paparazzi.snapshot {
        val state = sampleShelfState()
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize(), color = dev.cloudwind.app.ui.CwTheme.colors.sheetBg) {
                dev.cloudwind.app.ui.ClipDetailContent(
                    item = state.shelfItems[4],
                    categories = state.shelfCategories,
                    thumbPath = null,
                    onDismiss = {},
                    onMoveCategory = {},
                    onToggleFavorite = {},
                    onDelete = {},
                    onCopy = {},
                    onOpen = {},
                    onShare = {},
                )
            }
        }
    }

    @Test
    fun shelf_settings_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                dev.cloudwind.app.ui.SettingsScreen(
                    ui = sampleShelfState(),
                    onBack = {},
                    onSetDeviceName = {},
                    onSyncNow = {},
                    onOpenHomePc = {},
                    onOpenNotifications = {},
                    onToggleDarkTheme = {},
                )
            }
        }
    }
}
