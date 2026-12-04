# Cloudwind

**A clipboard-first shelf and fast two-way phone ↔ PC transfer app over your home Wi-Fi — with optional end-to-end encrypted phone backup.**

Cloudwind pairs your Android phone and Windows PC once over your local network (no cloud account required) so you can:

- **Drop into a pure-black top-edge Shelf** on Windows for clipboard history, favorites, Quick Send arrivals, and organized categories.
- **Sync shared categories two ways** between PC and phone over home Wi-Fi — add a clip on your phone and it appears on your PC Shelf; organize on your PC and it appears on your phone.
- **Send files, text, and links both ways at LocalSend speeds**.
- **Optionally back up your phone's photos, videos, and files** straight to your PC on Wi-Fi, with your own encrypted Cloudflare inbox as an away-from-home waiting room.

---

### Top-Edge PC Shelf (Windows)

Rest your pointer at the top center of any monitor, press `Ctrl+Shift+V`, or drag any file/text/link to the screen edge to drop into a category or Quick Send straight to your phone.

<p>
  <img src="docs/screenshots/shelf/01_history_dark.png" width="796" alt="Cloudwind top-edge Shelf in pure black: Search, Favorites, Quick Send, History, and categories with code, image, color, text, and link cards">
</p>

<details>
  <summary>More Shelf views — Quick Send arrivals &amp; Drag Mode</summary>
  <p>
    <img src="docs/screenshots/shelf/02_quick_send_ttl.png" width="796" alt="Shelf Quick Send tab showing items received from your paired phone with auto-expire countdown badges">
  </p>
  <p>
    <img src="docs/screenshots/shelf/15_drag_mode_devices.png" width="796" alt="Shelf Drag Mode: drop onto any category tile to keep permanently, or onto the Quick Send square to send directly to your phone">
  </p>
</details>

### Native PC Desktop App (`cloudwind-desktop`)

Launched on demand from the system tray — stays at **0 MB** when closed so the always-running background agent never carries UI overhead.

<p>
  <img src="docs/screenshots/desktop/library-grid.png" width="796" alt="Native Cloudwind Desktop app Library page: search, type filter pills, shared and private categories, and clipboard/shelf card grid">
</p>

<details>
  <summary>More Desktop views — Item Inspector and Settings</summary>
  <p>
    <img src="docs/screenshots/desktop/library-detail-image.png" width="796" alt="Desktop Library detail inspector showing image preview, metadata, Open, Show in folder, Send to, and Copy to clipboard">
  </p>
  <p>
    <img src="docs/screenshots/desktop/05_settings_viewport.png" width="796" alt="Desktop Settings page: Shelf hotkey, drag hot zone, hover-open delay, clipboard capture, retention limits, folders, and startup settings">
  </p>
</details>

### Android App (Clipboard-First, OLED Dark Mode)

<p>
  <img src="docs/screenshots/android/home-dark.png" width="195" alt="Android Home screen: paired PC connection status, All Clips, Favorites, From your PC, shared Collections, and Types">
  <img src="docs/screenshots/android/clips-dark.png" width="195" alt="Android All Clips 2-column grid with type filters for Text, Code, Link, Image, Color, and File cards">
  <img src="docs/screenshots/android/detail-dark.png" width="195" alt="Android Clip Detail view with collection picker, star/delete actions, Copy to clipboard, Open, and Share">
  <img src="docs/screenshots/android/settings-dark.png" width="195" alt="Android Settings: Device Name, PC Pairing, Sync Clips Now, Instant receive toggle, Dark OLED Theme, and Backup add-on">
</p>

---

## Direction going forward

Cloudwind started as a phone-to-PC photo backup tool and is now evolving into a **clipboard-first shelf with fast two-way phone ↔ PC transfer**, with full phone backup as an optional add-on (see [`docs/DIRECTION.md`](docs/DIRECTION.md) for the full design decisions):

1. **Clipboard and Shelf first.** The top-edge Shelf (History, Quick Send, Favorites, and custom categories) and the on-demand native desktop Library are the heart of Cloudwind.
2. **LocalSend-fast two-way transfer over LAN.** Pair once with a compact QR code (no cloud required) and name each device. Transfers between paired devices are accepted automatically over pinned keep-alive TLS at LocalSend-beating speeds.
3. **Shared categories by default, private when you want.** Shelf categories mirror two ways between PC and phone over home Wi-Fi with the PC as the single source of truth. Mark any category **private** to keep it strictly on the PC. Raw PC clipboard **History** is never synced.
4. **The cloud is for backup only.** Clipboard items, Shelf categories, shared-category sync, Quick Send, and PC ↔ phone sends are **100% LAN-only** — they never touch a cloud server. If the PC is unreachable on Wi-Fi, they queue or show a clear message instead of falling back to the cloud.
5. **Simple, privacy-respecting phone input — no IME, no clipboard snooping, no FCM.** Cloudwind will never ship an Android keyboard or read your phone's clipboard in the background. Items enter from the Android **Share sheet** with two direct actions: **Quick Send to PC** and **Add to category**. For background PC → phone delivery while the app is closed, turn on the opt-in **Instant receive** toggle (a lightweight `connectedDevice` foreground service holding a single LAN connection, off by default, with a 15-minute fallback check and zero cloud push).
6. **Runtime memory and speed above all.** Low RAM usage is the #1 priority, followed by LAN transfer speed. The native desktop UI (`cloudwind-desktop.exe`) is a separate on-demand executable so the background agent stays tiny (~3 MiB private bytes, event-driven ~11–40 idle wakeups/s).
7. **Phone backup stays as an optional add-on.** End-to-end encrypted photo, video, and non-media file backup — direct over home Wi-Fi or via your own free Cloudflare R2/D1 encrypted waiting room — lives cleanly under **Settings → Backup (add-on)**.

---

## Key features

### PC Shelf (Windows, preview)

The Shelf is a pure-black panel anchored to the top of your monitor that holds items sent from your phone, organized categories, and (if turned on) your PC clipboard history. Drag any card directly into another app — images, videos, and files drop as real files, while text, links, and colors drop as plain text.

- **Opening the Shelf:**
  - **Top-center hover:** Rest the pointer at the top center of any monitor (default `220 ms`) to drop the Shelf down; move away and it tucks back automatically. Fast passes, maximized browser tabs, Aero Snap drags, fullscreen games/videos, and the lock screen are ignored.
  - **Global hotkey:** Press `Ctrl+Shift+V` (customizable in Settings). Never steals focus from the app you are typing in.
  - **Drag Mode:** Drag a file, image, text, or link from any app to the top center of the screen to open Drag Mode — drop onto a category tile to save permanently, or onto the **Quick Send** square to send straight to your phone.
  - **Auto-reveal on arrival:** Slides in briefly when a Quick Send arrives from your phone (toggleable).
  - **Drag cards to file:** Drag any existing card directly onto a category or star pill to organize it.
- **Retention:**
  - **Quick Send:** Follows **Keep Temporary Files** (`1h` to `7d`, default `24h`). Click **Save** to keep permanently.
  - **Clipboard history (opt-in):** Keeps the last **500 items or 15 days** (configurable); favorites are kept.
  - **Categories:** Stay until you delete them. Shared with your paired phone by default; mark any category **private** to keep it PC-only.
- **Privacy — clipboard capture:** **Off by default** and strictly local to your PC (never synced or uploaded). When enabled, Cloudwind respects Windows private/exclusion clipboard formats, ignores common password managers (1Password, Bitwarden, KeePass, KeePassXC, LastPass, and others), ignores its own **Copy** actions, and never logs clipboard text. Press `Ctrl+Shift+Alt+P` to pause/resume capture at any time.
- **Privacy — link previews:** **Off by default.** When enabled, fetches page titles and `og:image` thumbnails with no cookies, a generic User-Agent, strict size/redirect/timeout caps, and DNS-checked blocking of localhost and private/link-local addresses.

> **Note:** The Shelf is currently built with the `shelf` Cargo feature (`cargo build --release -p cloudwind-agent --features shelf`, or `.\packaging\package-windows.ps1 -Shelf`).

### Native Desktop App (`cloudwind-desktop`)

Besides the Shelf, the desktop app is Cloudwind's only UI (the old browser dashboard is retired). Click the tray icon (or choose **Open Cloudwind** / **Send…**) to launch it on demand; it is a separate `cloudwind-desktop.exe` that talks to the agent's loopback-only JSON API (`127.0.0.1:47616`) and exits completely when closed, so the always-running agent carries no UI. If `cloudwind-desktop.exe` is missing, the tray shows a message asking you to reinstall.

- **Library:** Full-window search, type filters (Text, Code, Links, Images, Files, Colors), shared & private categories, drag-to-category, and a right-hand detail inspector (**Open**, **Show in folder**, **Send to…**, **Copy to clipboard**).
- **Send:** Drag-and-drop or **Paste & send** to your paired phone, monitor outgoing progress, and **Save** / **Open** / **Delete** received files.
- **Devices:** Rename this PC, view the compact LAN pairing QR code, and manage per-phone pairing records (rename or revoke access).
- **Settings:** Configure Shelf triggers, clipboard capture & retention, folders, autostart, the Start Menu install, and optional phone backup (photo library, cloud inbox status, last check, sync errors, throughput). A **Recent activity** list shows this session's backups, received files, and errors. Dark only.

### Shared categories & two-way Android app

- **Shared Collections:** Categories created on the PC or phone sync both ways over home Wi-Fi ([`docs/SHELF_SYNC.md`](docs/SHELF_SYNC.md)). Add, star, move, or delete items and create, rename, recolor, or delete categories from either device. Deleting a category keeps its items on the PC (uncategorized).
- **Android Share sheet:** Share anything from any app directly to **Quick Send to PC** (lands in the PC's Quick Send / Received folder) or **Add to category** (with a **New category** option; stays in that category without cluttering Quick Send). Both queue on the phone and transfer over LAN.
- **PC → phone Quick Send:** Drag files, text, or links onto the Shelf's **Quick Send** target or use the desktop **Send** page. Items queue on the PC if the phone is offline (expiring after 7 days) and download with resume support over pinned Wi-Fi.
  - Files land in Android **Downloads**; short text and links arrive as heads-up notifications with **Copy / Open / View** and appear under **From your PC**; long text arrives as `message.txt`.
  - Enable **Settings → Instant receive** on Android for seconds-fast background delivery over Wi-Fi while the app is closed (off by default; 15-minute periodic check always remains active). Details: [`docs/PHONE_OUTBOX.md`](docs/PHONE_OUTBOX.md).

### Performance & footprint

Measured on Windows 11 x64 (details in [`docs/LAN_SPEED.md`](docs/LAN_SPEED.md) and [`docs/SIZE_MEMORY.md`](docs/SIZE_MEMORY.md)):

- **LAN throughput:** Custom keep-alive `rustls` server (`lan_http.rs`) + `LanHttp` phone client with on-the-fly SHA-256 hashing and batched planning — **~1.8–2.3× faster** than LocalSend's receiver on large files (~820–1,380 MB/s local stack) and **0.28 ms** per plan round trip (down from 15.6 ms).
- **Agent memory & idle cost:** ~**3.1–3.2 MiB** private bytes idle (~4.9 MiB private WS with 500 items & thumbnails loaded, trimming back to <1 MiB hidden), event-driven idle at **~22–43 ctx/s** while active and **~11–12 ctx/s** idle (~0% CPU).
- **Desktop app memory:** ~**13 MiB** private WS with 500 items and thumbnails open, exiting cleanly to **0 MB** when closed.

---

## Optional add-on: Phone Backup (Photos, Videos & Files)

Cloudwind's full phone backup stays built in as an optional add-on under **Settings → Phone backup** in the desktop app.

- **Direct at home, encrypted cloud inbox away from home:** On home Wi-Fi, photos and files transfer directly to your PC with no size limits. Away from home, cloud-enabled folders encrypt on-device with **XChaCha20-Poly1305** and upload to your own free Cloudflare R2/D1 inbox, which drains automatically once your PC verifies each file's SHA-256 hash.
- **Media & Files tabs:** Auto-discovers Camera, WhatsApp, Telegram, Canva, Screenshots, and more (mapped to clean 1-level PC subfolders in your **Photo Library**), plus a dedicated **Files** tab for Documents, Downloads, Music, Recordings, WhatsApp Documents, and custom SAF folders (backed up into a separate **Files Backup** folder preserving nested subfolders). Every folder supports custom PC folder mapping and a **Home Wi-Fi Only** toggle.
- **Safe "Free up space":** Only offers to remove photos verified byte-for-byte on your PC, moving them to Android's trash (restorable for 30 days). Edited photos and non-media Files Backup items are never offered for deletion.
- **Resilient controls:** Optional **Start Delay** grace period (`Off`–`10 min`, default `1 min`), **Large Files** threshold (default `50 MB`), **Wi-Fi Only** and **Wait for Charger / Battery** gates, persistent 4-column **History** with cached 320px WebP thumbnails, and stall warnings.

<details>
  <summary>Backup add-on screenshots</summary>
  <p>
    <img src="docs/screenshots/sync-dark.png" width="195" alt="Backup Sync screen in OLED Dark Mode: 3-color precision ring while connected directly to Home PC">
    <img src="docs/screenshots/folders-dark.png" width="195" alt="Backup Folders screen in OLED Dark Mode: auto-discovered device folders and custom folder picker">
    <img src="docs/screenshots/history-dark.png" width="195" alt="Backup History screen in OLED Dark Mode: 4-column backed-up photo grid with cached thumbnails">
    <img src="docs/screenshots/settings-dark.png" width="195" alt="Backup Rules &amp; Settings in OLED Dark Mode: Start Delay, Large Files, Wi-Fi Only, and Battery rules">
  </p>
  <p>
    <img src="docs/screenshots/desktop/04_settings_full.png" width="796" alt="Desktop Settings page, Phone backup section: stored and pending counts, cloud inbox usage, throughput, cloud worker host, last check, folders, and Recent activity">
  </p>
</details>

**Works with your photo app:** Point [Immich](https://immich.app) (External library + periodic scan), [LibrePhotos](https://librephotos.com), [PhotoPrism](https://www.photoprism.app), [Nextcloud](https://nextcloud.com), or plain File Explorer at your Photo Library folder — Cloudwind writes plain, normal files there. Don't put a photo app's own database/thumbnails inside the library folder.

---

## Setup

### What you need

- **Windows PC** (ready-made downloads in [Releases](https://github.com/Punit-Dethe/cloudwind/releases/latest)); Linux and macOS can build the agent from source.
- **Android phone** running **Android 11 or newer** (iOS is out of scope due to background execution limits).
- **No cloud account required** for LAN pairing, Shelf, shared categories, Quick Send, or PC ↔ phone transfers. A free **Cloudflare account** is only needed if you turn on away-from-home cloud backup.

### 1. Set up the PC

Download `cloudwind-v0.1.1-windows-x86_64.zip` from [GitHub Releases](https://github.com/Punit-Dethe/cloudwind/releases/latest) (or [build from source](#build-from-source) with `--features shelf` for the Shelf preview) and extract `cloudwind.exe`, `cloudwind-app.exe`, and `cloudwind-desktop.exe` anywhere: the zip is portable.

**First run needs no terminal:** double-click `cloudwind-app.exe`. If there is no config yet, it creates one with the same defaults as `cloudwind init` (a fresh library key, LAN only, Shelf on, no cloud backup), starts in the system tray, and opens the desktop window once. Where things live:

| What | Where |
| --- | --- |
| Config, library key, TLS certificate, Shelf database | `%USERPROFILE%\.config\cloudwind` (`config.json` and `state\`) |
| Files received from the phone (Save to PC, Quick Send) | `%USERPROFILE%\Downloads\Cloudwind` |
| Other backed-up files (documents, audio, …) | `%USERPROFILE%\Documents\Cloudwind` |
| Backed-up photos and videos | `%USERPROFILE%\Pictures\Cloudwind` |

The three folders can be changed later in Settings. An existing config is never overwritten; if it can't be read, Cloudwind shows an error instead of replacing it. Deleting the program folder doesn't remove your data; delete `%USERPROFILE%\.config\cloudwind` too for a clean slate.

To choose the photo folder yourself, or to start with Windows, use PowerShell instead:

```powershell
.\cloudwind.exe init --library D:\Photos
.\cloudwind.exe install --autostart
```

- **`init`** generates your config, TLS certificate, and **library key** (`%USERPROFILE%\.config\cloudwind\config.json`). Save the key somewhere safe if you plan to use the cloud backup inbox.
- **`install --autostart`** registers Cloudwind in your Start Menu and starts it quietly in the system tray at login. Click the tray icon (or **Open Cloudwind**) and go to **Devices → Show QR** (or run `.\cloudwind.exe pair --svg pair.svg` / `.\cloudwind.exe run`).
- **Windows Firewall:** Allow `cloudwind` when prompted on the first run (for Private networks, or Public if your home Wi-Fi is marked Public) so your phone can connect directly.

### 2. Set up the phone

1. **Install the app** — download `cloudwind-v0.1.1-android.apk` from [GitHub Releases](https://github.com/Punit-Dethe/cloudwind/releases/latest) (or build from source) and install it.
2. On the same Wi-Fi network as your PC, tap **Scan QR Code** and scan the QR shown in **Devices** on your PC (or paste the `cloudwind://pair/…` code).
3. **Allow notifications** so PC → phone sends appear with **Copy / Open / View** actions.
4. *(Optional)* Turn on **Settings → Instant receive** if you want PC → phone sends to arrive within seconds while the app is closed, and set Cloudwind's Android battery usage to **Unrestricted**.

### 3. Optional: Create your encrypted cloud inbox (for away-from-home backup)

Skip this step if you only use LAN pairing, Shelf, shared categories, Quick Send, and PC ↔ phone transfer.

With [Node.js](https://nodejs.org) installed, generate two 64-hex random tokens (`openssl rand -hex 32`) for `PHONE_TOKEN` and `AGENT_TOKEN`, then deploy the Worker on your own Cloudflare account:

```sh
cd worker
npm install
npx wrangler login                                                    # sign in to Cloudflare
npx wrangler r2 bucket create cloudwind-inbox
npx wrangler d1 create cloudwind-status                               # copy database_id into wrangler.toml
npx wrangler d1 execute cloudwind-status --remote --file=schema.sql   # fresh installs only
npx wrangler deploy                                                   # prints https://cloudwind.<you>.workers.dev
npx wrangler secret put PHONE_TOKEN                                   # paste phone token
npx wrangler secret put AGENT_TOKEN                                   # paste PC token
```

Then pass `--worker-url https://cloudwind.<you>.workers.dev` (with `CLOUDWIND_AGENT_TOKEN` and `CLOUDWIND_PHONE_TOKEN` set) during `cloudwind init`, or add a `worker` block (`url`, `agent_token`, `phone_token`) to `config.json`, restart the agent, and re-pair the phone. In the Android app, open **Settings → Backup (add-on)**, choose **Allow all** for photos/videos, and set battery usage to **Unrestricted**.

**Cloudflare free-tier guardrails:** Cloudflare's free plan gives 10 GB-month R2 storage and 100,000 Worker requests/day. Cloudwind caps the inbox at **8 GB**, cleans up verified copies after **7 days** (or sooner above 60% full — unsynced files are *never* evicted), allows single cloud files up to **5 GB**, and uses ~3 requests per photo. Customize in `worker/wrangler.toml`.

---

## Privacy and security

- **LAN-only Shelf, categories, and Quick Send:** Clipboard history, Shelf categories, shared-category sync, Quick Send, and PC ↔ phone sends stay strictly on your local network and never touch a cloud server.
- **Pinned TLS + per-device revocation:** Every LAN connection uses HTTPS pinned to your PC's certificate fingerprint learned at pairing, authenticated with per-device bearer tokens that you can rename or revoke individually from **Devices**.
- **End-to-end encrypted cloud backup:** When the optional backup inbox is enabled, every file — including its name, size, and timestamp — is encrypted on the phone with **XChaCha20-Poly1305** before leaving the device. Your library key is wrapped by Android Keystore on the phone and never sent to the cloud.
- **Your infrastructure, your keys:** The optional cloud inbox runs on your own Cloudflare account with separate non-destructive phone and PC tokens.

---

## Backup and restore of the shelf

The PC Shelf stores its index and app-owned files under `%USERPROFILE%\.config\cloudwind\state\` (or beside your `--config` file if you use a custom config path):

- **`state\shelf.db`** — SQLite metadata index (text clips, links, colors, favorites, categories, and file links). Runs in WAL mode (`shelf.db-wal`, `shelf.db-shm`).
- **`state\shelf\`** — Owned payload files (captured screenshots, small copied files, and `thumbs\` preview cache).
- **`%USERPROFILE%\Downloads\Cloudwind\`** *(optional)* — Quick Send and saved phone files linked from the shelf.

### Backing up consistently

Always copy **`shelf.db` and `state\shelf\` together** so database rows and owned files stay in sync. Do not raw-copy `shelf.db` while Cloudwind is running without using the SQLite backup API, as uncommitted WAL frames can leave an inconsistent copy.

- **Option 1 — Stop the agent (simplest):**
  1. Right-click the Cloudwind tray icon and choose **Quit** so `shelf.db` checkpoints its WAL and closes cleanly.
  2. Copy `%USERPROFILE%\.config\cloudwind\state\shelf.db` and `%USERPROFILE%\.config\cloudwind\state\shelf\` to your backup location (plus `shelf.db-wal` / `shelf.db-shm` if present).
- **Option 2 — Online backup while running (SQLite Backup API):**
  1. Snapshot the database consistently with SQLite's online backup API (for example via `sqlite3`):
     ```powershell
     sqlite3 "$env:USERPROFILE\.config\cloudwind\state\shelf.db" ".backup 'D:\Backup\cloudwind-shelf\shelf.db'"
     ```
  2. Copy `%USERPROFILE%\.config\cloudwind\state\shelf\` alongside the backed-up `shelf.db`.

### Restoring

1. **Quit** Cloudwind from the system tray so no process holds `shelf.db` open.
2. Delete any leftover `shelf.db-wal` and `shelf.db-shm` files in `%USERPROFILE%\.config\cloudwind\state\`.
3. Copy your backed-up `shelf.db` and `shelf\` folder back into `%USERPROFILE%\.config\cloudwind\state\`.
4. Start Cloudwind again.

> **Automatic corruption recovery:** If `shelf.db` is ever damaged at startup, Cloudwind never deletes it. It moves the database and its WAL/SHM files aside to `shelf.corrupt-<timestamp>.db*`, leaves `state\shelf\` untouched on disk, starts a fresh database, and shows a banner in the desktop app and Shelf so you can inspect or restore from a backup.

---

## Troubleshooting

**The phone can't reach the PC on Wi-Fi.**
- Confirm Cloudwind is running in the tray (or `cloudwind run` in a terminal) and both devices are on the same Wi-Fi.
- Confirm Windows Firewall allows `cloudwind` for your Wi-Fi's network profile (Private vs Public).
- If a phone cannot reach the PC, use the same Wi-Fi or Ethernet LAN and check that Windows marks the network **Private**. Run `cloudwind.exe install` from an administrator terminal to register an inbound TCP rule for the installed Cloudwind app on Private networks. For portable copies, allow the executable you run in Windows Security. Guest Wi-Fi and access-point isolation can block device-to-device traffic.
- LAN features try both the QR-advertised and last-seen PC addresses. If your PC's IP changed and it can't reconnect, show a fresh QR code in **Devices** and re-pair (or assign a DHCP reservation on your router).

**PC → phone sends take a while when the Android app is closed.**
- By default, Cloudwind checks every 15 minutes in the background. Enable **Settings → Instant receive** on Android for seconds-fast LAN delivery while the app is closed, and set Android battery optimization for Cloudwind to **Unrestricted**.

**Backups stopped after a while, or a file says "waiting for Wi-Fi / home network".**
- Set Cloudwind's battery setting to **Unrestricted**.
- "Waiting for Wi-Fi" comes from the **Wi-Fi Only** rule for large cloud uploads (adjust the **Large Files** threshold or toggle off).
- "Waiting for your home network" means that folder has **Home Wi-Fi Only** turned on in **Backup → Folders**.

**The PC prints `FAILED … not a Cloudwind file`.**
- An object in the cloud inbox was encrypted with a different key (for example, from an old pairing or test). The PC backs off up to 6 hours automatically and never loops tightly.

---

## Status

Cloudwind is an active, working build on Windows and Android.

- **Done:**
  - Pure-black Windows top-edge **Shelf** (`--features shelf`): hover-open at top center, global hotkey (`Ctrl+Shift+V`), Drag Mode with category tiles & Quick Send square, drag cards out into any app or onto category pills, opt-in clipboard capture, opt-in link previews, and thumbnails.
  - On-demand native **Desktop app** (`cloudwind-desktop.exe` in Slint): **Library** (grid, search, type filters, detail inspector, drag-to-category, private categories), **Send**, **Devices** (compact LAN v2 QR pairing, per-phone tokens, rename & revoke), and **Settings**.
  - **Shared-category two-way LAN sync** between PC Shelf and Android app (PC source of truth, private categories stay PC-only).
  - **Clipboard-first Android app** (OLED dark mode): Home, All Clips grid, Clip Detail, Android Share sheet (**Quick Send to PC** & **Add to category**), **From your PC** feed, and opt-in **Instant receive** (`connectedDevice` foreground service over LAN, no FCM).
  - **LocalSend-level LAN transfer speed** (keep-alive `rustls` server + `LanHttp` client, on-the-fly hashing, batched planning).
  - **Event-driven low-footprint agent** (~3 MiB idle RAM, ~11–40 idle wakeups/s).
  - **Optional Phone Backup add-on:** encrypted cloud inbox + direct Wi-Fi sync, resumable large-file transfers, Media & Files backup with nested subfolder preservation, Start Delay, edit detection, persistent History cache, and trash-safe **Free up space**.
- **Tested:**
  - Automated Rust (`cargo test`), Kotlin (`:core:test`, `:app:testDebugUnitTest`), Paparazzi UI snapshots, Shelf/Desktop visual & live drag/memory harnesses, LAN benchmarks, and live Cloudflare Worker end-to-end tests.
  - Real-hardware Android ↔ Windows 11 direct sync, Quick Send, Files Backup, and Shelf workflows.
- **Next / Planned:**
  - Promote Shelf from `--features shelf` preview into the default Windows release build.
  - Private-category UX polish and device measurements for Instant receive battery/latency.
  - Zero-config LAN discovery without re-pairing on IP changes (mDNS).
  - Prebuilt Linux and macOS binaries & guided first-run wizard.
  - Optional photo-app scan hooks (e.g. Immich library scan trigger) and local search enhancements.

---

## Build from source

**PC agent & native desktop app (Rust):**

```sh
cargo build --release -p cloudwind-agent --features shelf   # → target/release/cloudwind(.exe) & cloudwind-app.exe (with Shelf)
cargo build --release -p cloudwind-desktop                  # → target/release/cloudwind-desktop(.exe)
```

To build the Windows release zip (with `THIRD_PARTY_LICENSES.md`):

```powershell
.\packaging\package-windows.ps1 -Shelf
```

**Android app** (requires JDK 17 and Android SDK with `ANDROID_HOME` set):

```sh
cd android
./gradlew :app:assembleDebug                                # → app/build/outputs/apk/debug/app-debug.apk
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

**Tests:**
- Rust workspace: `cargo test` (and `cargo test -p cloudwind-agent --features shelf`)
- Android core & app: `cd android && ./gradlew :core:test :app:testDebugUnitTest`
- Worker: `cd worker && npx tsc --noEmit` (plus `worker/smoke.sh` and `worker/limits-test.sh`)

### Project layout

| Path | What |
| --- | --- |
| `crates/cloudwind-core` | Encrypted file format and crypto (XChaCha20-Poly1305 STREAM, Rust). |
| `crates/cloudwind-agent` | Background PC agent (`init`, `pair`, `run`, `sync`, `status`), LAN server, cloud pull, tray, and the loopback JSON API the desktop app uses (no UI of its own). `--features shelf` enables the Shelf. |
| `crates/cloudwind-shelf-core` | Shelf item model, SQLite store, shared-category sync, retention, clipboard capture rules, thumbnails, and link previews (OS-independent). |
| `crates/cloudwind-platform` | Native Windows Shelf bindings: no-focus notch window, OLE drag-and-drop, hot zone, hover trigger, hotkeys, clipboard listener, and shell thumbnails. |
| `crates/cloudwind-shelf-ui` | The top-edge Shelf window (Slint). |
| `crates/cloudwind-desktop` | On-demand native desktop app (Slint), the only Cloudwind UI: Library, Send, Devices, and Settings. |
| `worker/` | Optional Cloudflare Worker (R2 inbox + D1 status DB) for away-from-home phone backup. |
| `android/core` | Plain Kotlin: crypto, file format, keep-alive `LanHttp`, shelf sync, outbox, and cloud clients. |
| `android/app` | Clipboard-first Android app (Jetpack Compose, WorkManager, and optional Backup add-on). |

### Deeper docs

- [`docs/DIRECTION.md`](docs/DIRECTION.md) — Product direction and architecture decisions.
- [`docs/SHELF_PLAN.md`](docs/SHELF_PLAN.md) — Shelf architecture and work plan.
- [`docs/SHELF_SYNC.md`](docs/SHELF_SYNC.md) — Two-way shared-category sync protocol (v1).
- [`docs/PHONE_OUTBOX.md`](docs/PHONE_OUTBOX.md) — PC → phone Quick Send outbox and Instant receive protocol.
- [`docs/LAN_SPEED.md`](docs/LAN_SPEED.md) — LAN throughput benchmarks vs LocalSend.
- [`docs/SIZE_MEMORY.md`](docs/SIZE_MEMORY.md) — Binary size, runtime RAM, and idle wakeup measurements.
- [`docs/DIRECT_SYNC.md`](docs/DIRECT_SYNC.md) — Home-network backup protocol and rules.
- [`docs/HOVER_TRIGGER.md`](docs/HOVER_TRIGGER.md) — Top-center Shelf hover trigger design.
- [`docs/TESTING.md`](docs/TESTING.md) — Manual test checklist (Windows Shelf, desktop app, and Android).
- [`docs/research/BACKGROUND_DELIVERY.md`](docs/research/BACKGROUND_DELIVERY.md) — Android background delivery research.
- [`docs/PLAN.md`](docs/PLAN.md) & [`docs/HANDOFF.md`](docs/HANDOFF.md) — Original backup product plan and contributor history.

---

## License & acknowledgments

Cloudwind's own source code is dual-licensed under **MIT OR Apache-2.0**.

**Shelf and Desktop UI built with [Slint](https://slint.dev).**

<a href="https://slint.dev"><img src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png" alt="Made with Slint" height="60"></a>

Slint is used under the [Slint Royalty-free Desktop, Mobile, and Web Applications License 2.0](https://github.com/slint-ui/slint/blob/master/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md). Windows releases include `THIRD_PARTY_LICENSES.md` with the licenses of every bundled library.
