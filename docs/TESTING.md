# Testing Cloudwind at home (first run)

You need: the Windows PC on your home Wi-Fi (or wired), and the Android phone (Android 11+).

## 1. PC
1. Make a folder, e.g. `C:\Cloudwind`, and put `cloudwind.exe` and `setup.ps1` in it.
2. Open PowerShell in that folder and run:
   `powershell -ExecutionPolicy Bypass -File .\setup.ps1`
   It creates the config (photos land in `Pictures\Cloudwind`) and shows the pairing QR. It also writes
   `pair.svg`: open it in a browser if the QR in the console looks garbled.
3. Start the agent and leave the window open:
   `.\cloudwind.exe run`
   When Windows Firewall asks, allow **Private networks** (that's how the phone reaches the PC directly).

## 2. Phone
1. Install `Cloudwind.apk` (allow "install unknown apps" for your browser/file manager when asked).
2. Open it, tap **Scan QR code**, scan the code. Allow photos/videos and notifications.
3. Tap **Battery settings** and set Cloudwind to *Unrestricted* (or "Don't optimise").

## 3. Things to try (and what should happen)
| Try | Expect |
| --- | --- |
| On home Wi-Fi with `cloudwind run` open, take a photo | Within about a minute it appears in `Pictures\Cloudwind`; the app says "PC found on your home network" and the last pass shows "sent directly". Tap **Back up now** to skip the wait. |
| Turn the phone's Wi-Fi off (mobile data), take a photo | Small photos still upload to the cloud; the PC window prints `synced …` within ~60 s. |
| On mobile data, record a video bigger than 50 MB | Held back: "waiting for Wi-Fi". Back on Wi-Fi it goes (directly if the PC is on). |
| Turn on **Include all folders**, take a screenshot, on mobile data | Screenshots are Home-only: "waiting for your home network". On home Wi-Fi it goes straight to the PC and never touches the cloud. |
| Close `cloudwind run`, take photos on Wi-Fi | They go to the cloud. Start `cloudwind run` again: it pulls them. |
| Tap **Free up space** | Android asks once; photos move to the phone's trash (restorable ~30 days). |
| On the PC: `.\cloudwind.exe status` | What's waiting, inbox use, and when the phone last checked in. |

## 4. What to send back if something is off
- A screenshot of the app's home screen (the "Last problem" / "Held back" lines matter most).
- The text in the `cloudwind run` window.
- What you did just before.

## Known gaps for this first test
- The Windows build is cross-compiled and was not run on Windows before you (it builds cleanly; the same code passes all tests on Linux).
- Finding the PC uses an encrypted hint relayed through your Worker, so the first direct sync needs internet on both. Local-only discovery (mDNS) isn't built yet.
- Photos edited after backup are kept on the phone (not offered for deletion) and backed up again; they arrive on the PC as a second file.

## Developer checks (run before merging any change)
From the repository root:

| Command | What it proves |
| --- | --- |
| `cargo test --workspace` | All unit tests, including the shelf crates (`cloudwind-shelf-core`, `cloudwind-platform`, `cloudwind-shelf-ui`). |
| `cargo build -p cloudwind-agent --no-default-features` | The agent still builds without the shelf. |
| `cargo build -p cloudwind-agent --features shelf` | The agent builds with the Shelf backend and LocalSend receiver. |
| `cargo test -p cloudwind-agent --features shelf` | Shelf wiring: bridge, API, clipboard capture policy, thumbnails, link previews (loopback server only). |
| `cargo test -p cloudwind-shelf-core --all-features` | SQLite store, thumbnail cache and link-preview fetcher (loopback, no internet). |
| `cargo test -p cloudwind-platform -- --ignored --test-threads=1` and `cargo test -p cloudwind-agent --features shelf live_ -- --ignored` | Windows only. Live clipboard tests (watcher formats, privacy exclusion, self-copy suppression) and live top-center hover tests (idle CPU/wakeup sampling and cursor dwell trigger). Clipboard tests overwrite and restore clipboard text; hover cursor test moves and restores the pointer. |
| `cargo clippy --workspace --all-targets` | No new lints (the older agent code has some known warnings). |
| `cargo check --target x86_64-unknown-linux-gnu -p cloudwind-shelf-core -p cloudwind-platform` | The OS-free core and the non-Windows platform stubs compile for Linux (needs `rustup target add x86_64-unknown-linux-gnu`). |

Notes:
- `cloudwind-shelf-ui` cannot be cross-checked for Linux from Windows: Slint's font stack needs the Linux `fontconfig`
  headers (`yeslogic-fontconfig-sys` build script fails). Check it on a Linux machine with `libfontconfig1-dev` instead.
- The shelf fakes (`FakeStore`, `FakeShelfApi`) live behind the `fake` feature of `cloudwind-shelf-core`:
  `cargo test -p cloudwind-shelf-core` enables them automatically.

### Windows release zip and third-party licenses
- `.\packaging\package-windows.ps1` (add `-Shelf` for the Shelf preview) builds the release, regenerates
  `THIRD_PARTY_LICENSES.md` and writes `dist\cloudwind-v<version>-windows-x86_64.zip` with both executables, `README.md`
  and the license file. It needs `cargo install cargo-about --locked --features cli` once.
- `.\packaging\third-party-licenses.ps1` only regenerates the root `THIRD_PARTY_LICENSES.md`. Run it after any
  dependency change and commit the result. It fails if a crate has a license that `packaging\about.toml` doesn't accept
  (only permissive licenses are; Slint is used under its Royalty-free License 2.0).
- For a release that includes the Shelf, also put the **Made with Slint** badge from `README.md` in the GitHub release
  notes (the Slint Royalty-free License asks for it on the download page).

## Shelf (Windows preview) manual checklist

Each item is *action → expected*. Tick it only after running it on Windows. Sources: `docs/SPIKE_RESULTS.md`,
`docs/SPIKE_RESULTS_DRAG.md` and `docs/LOCALSEND_NOTES.md` have the background and the standalone spike examples.

### Setup (disposable config)

Use a throwaway config and state folder, never your real one. Pick other ports if these are taken.

```powershell
$shelfTest = Join-Path $env:TEMP ("cloudwind-shelf-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path "$shelfTest\inbox" | Out-Null
cargo run -p cloudwind-agent --features shelf --bin cloudwind -- --config "$shelfTest\config.json" init --library "$shelfTest\photos" --inbox "$shelfTest\inbox"
```

In that config, set `files_dir` and `receive_dir` to folders inside `$shelfTest` (double backslashes in JSON). The agent
keeps its state (`shelf.db`, `shelf\`, `shelf\thumbs\`) next to the config. Leave the dashboard's Windows startup and
install settings alone during the test.

```powershell
cargo run -p cloudwind-agent --features shelf --bin cloudwind -- --config "$shelfTest\config.json" run --bind 127.0.0.1 --port 47715 --ui-port 47716 --open
```

If your build still uses the logging stand-in for the Shelf window, the window items below show up as **Shelf preview:
show / toggle / enter drag mode** entries in the dashboard's Overview activity instead.

### Dashboard settings and LocalSend banner
- [ ] Open **Settings → Shelf** → **Receive with LocalSend**, **Clipboard capture** and **Link previews** are off.
- [ ] Enter an invalid hotkey → the dashboard shows an error. Save a valid one, change the hot-zone edge and the clipboard
  retention, restart with the same config → all settings persisted.
- [ ] With LocalSend on, send from an unknown device → the banner shows the sender and file names with **Accept**,
  **Reject** and (for certificate-authenticated senders) **Always trust this device**.

### Window, hotkey and tray (from SPIKE_RESULTS.md)
- [ ] Caret in Notepad, press **Ctrl+Shift+V**, keep typing, hover and click a card → the Shelf slides in at the top
  center of the monitor under the pointer, reacts to the pointer, and typing continues in Notepad with the caret unmoved.
- [ ] **Esc**, then open and close ten times → it slides both ways; Notepad still receives Esc.
- [ ] While open, check the taskbar and Alt+Tab → no Shelf button or Alt+Tab entry; it stays above normal windows.
- [ ] Tray → **Open shelf** twice → opens, then closes.
- [ ] Display scaling 125%, 150%, 200% and a second monitor → hotkey Shelf stays top center of the primary work area;
  drag mode opens on the monitor under the pointer.
- [ ] Send a Quick Send item from the phone → the Shelf slides in with the new card. Repeat during fullscreen video → it
  does not appear.
- [ ] Quit from the tray and restart → the hotkey is released on quit and works again after restart.

### Drag out, drag in and hot zone (from SPIKE_RESULTS_DRAG.md)
- [ ] Drag an image, a video and a file card into an Explorer folder → real files are copied with their names.
- [ ] Drag a text, a link and a color card into a browser text box and into Notepad → plain text is inserted (URL and
  `#RRGGBB` as text, never a `.txt` file).
- [ ] Drag a file card and a text card into a WhatsApp or Telegram Desktop draft → attachment and inserted text.
- [ ] Drag an Explorer file slowly to the top center → drag mode opens with the categories and the Quick Send box.
  Repeat with a fast sweep, a browser text selection and a link. Drop on a category → item saved there; drop on
  **History** → saved to the clipboard lane; Esc → cancelled.
- [ ] Drag a window by its caption to the top center until it snaps → the Shelf does not open. Click controls on the top
  pixel row of a maximized window → they work.
- [ ] Repeat the hot zone at 125/150/200% and across monitors (one to the left or above) → the strip follows the
  pointer's monitor. In fullscreen video or a game → inactive until you exit.

### LocalSend receive (from LOCALSEND_NOTES.md)
- [ ] Turn on **Receive with LocalSend** → the phone's LocalSend lists **Cloudwind Shelf** (allow Private networks if
  Windows Firewall asks).
- [ ] Send a photo from an unknown device and **Reject** → nothing arrives. Resend and **Accept** → the photo appears in
  Quick Send and in the Received\Temp folder.
- [ ] Send a short multiline message with non-ASCII text → a text card appears; **Copy** puts the exact text on the
  clipboard; the activity feed says a message arrived without showing it.
- [ ] Set a PIN → the sender has to enter it. **Always trust this device** → the next offer skips the banner. Remove it
  from **Trusted devices** → it prompts again.
- [ ] Turn receiving off → new transfers fail (a phone may show a cached entry for a short while).
- [ ] Run the official LocalSend app on the PC too → both appear on the phone on different ports and each gets its own
  transfers.

### LocalSend send (from LOCALSEND_NOTES.md)
- [ ] Phone with LocalSend open on the same Wi-Fi → it appears as a device chip on the Quick Send box.
- [ ] Drop a photo on the Quick Send box → the phone asks, then the photo arrives with its original name; progress shows.
- [ ] Send a text card → it arrives as a message, not a file. Text plus a file → the file and `message.txt`.
- [ ] Decline on the phone → **Rejected**. PIN required on the phone → the Shelf asks for it; a wrong PIN asks again.
- [ ] Cancel a large video while sending → the phone shows it cancelled, with no partial file.
- [ ] Guest Wi-Fi or AP isolation → no devices; the Quick Send box is disabled and says why.

### Thumbnails
Copy (or send) each file onto the Shelf and wait a moment.
- [ ] JPG photo → its thumbnail replaces the placeholder.
- [ ] Transparent PNG → the thumbnail keeps the transparency (no black background).
- [ ] HEIC photo with Microsoft's **HEIF Image Extensions** installed → thumbnail. Without the extension → generic icon.
- [ ] MP4 and MOV videos → a frame from the video.
- [ ] PDF → the first page (or the PDF reader's icon if it has no thumbnail handler).
- [ ] A file type with no thumbnail provider (e.g. `.xyz`) → its file-type icon, no error.
- [ ] Delete a card → its PNG in `<state>\shelf\thumbs\` is gone.

### Clipboard capture
Turn on **Clipboard capture** first. The History lane is the clipboard lane.
- [ ] Copy text in Notepad → a text card appears in History with Notepad as the source.
- [ ] Copy a link from the browser address bar → a link card. Copy `#0080ff` → a color card with a blue swatch.
- [ ] In a browser, right-click an image → **Copy image** → an image card (PNG in `<state>\shelf\`).
- [ ] Snipping Tool (Win+Shift+S) → an image card.
- [ ] In Explorer copy a file under 50 MB → a file card whose file is a copy in `<state>\shelf\`. Copy a file over 50 MB
  → a file card that points to the original (no copy made).
- [ ] Copy a password from a password manager (KeePassXC, Bitwarden, 1Password) → **nothing** is captured.
- [ ] Compare with **Win+V** clipboard history → items Windows hides from history are also missing from the Shelf.
- [ ] Click **Copy** on a Shelf card, then paste in Notepad → it pastes, and **no new card** appears in History.
- [ ] Press **Ctrl+Shift+Alt+P** → activity says capture is paused; copies are not captured. Press it again → resumed.
- [ ] Copy the same text twice within 2 seconds → one card.
- [ ] Turn **Clipboard capture** off → copies are no longer captured and the pause hotkey is released.

### Link previews
- [ ] With **Link previews** off (default), copy or send a link → the card shows only the URL and no request is made
  (optional: watch with Resource Monitor → Network).
- [ ] Turn **Link previews** on → recent link cards and new ones get the page title and a preview image.
- [ ] Copy `http://localhost:8080/` or a `192.168.x.x` link → never fetched; only the URL shows.
- [ ] Copy a few links and immediately turn **Link previews** off → pending previews stop; nothing new appears.
- [ ] Delete a link card with a preview → its `link-*.png`/`.jpg` image in `<state>\shelf\thumbs\` is gone.

### Top-center hover open and auto-close
See `docs/HOVER_TRIGGER.md` for the adaptive polling design, idle measurements, and state machines.
- [ ] Move the pointer to the top center of the monitor and rest for ~220 ms with no mouse button held → the Shelf opens
  in normal mode on that monitor without stealing keyboard focus from Notepad/browser.
- [ ] Maximized browser with tabs at `y = 0`: sweep quickly across the top center, and click several tabs near the top
  center (leaving the pointer resting on the clicked tab) → clicks reach the tabs normally and the Shelf does **not**
  open. Move down into the page and back to the top center without clicking → opens cleanly.
- [ ] Fullscreen video (YouTube F11 / VLC), PowerPoint slideshow, or fullscreen game → hovering the top center stays
  inactive until you exit fullscreen.
- [ ] Lock the workstation (**Win+L**) and unlock → no phantom opens while locked; hovering works again after unlock.
- [ ] Drag a window by its title bar to the top center (Aero Snap) and release at the top edge → the Shelf does **not**
  open (neither drag mode nor hover mode).
- [ ] Drag an Explorer file to the top center with left button held → opens in **drag mode** (not normal hover mode),
  and dropping works as before.
- [ ] Multi-monitor and DPI scaling (125% / 150% / 200%, including monitors to the left or above): rest at the top center
  of each monitor → the Shelf opens on that monitor with properly scaled activation width and bounds.
- [ ] Hover-open the Shelf, move the pointer outside the Shelf + ~24 px margin → stays open if you move back inside
  within ~400 ms; stays outside >400 ms → closes automatically.
- [ ] Hover-open the Shelf, then engage it and move the pointer far outside for >2 s:
  - Click the search field (or press **Ctrl+F**) → stays open while focused; **Esc** closes and restores focus.
  - Open a card's **Move to category** menu, **+** add-category prompt, or **About** overlay → stays open while open;
    once dismissed, auto-closes ~400 ms after pointer is outside.
  - Drag a card out of the Shelf into Explorer → stays open during the OLE drag; auto-closes ~400 ms after drop.
  - Start a LocalSend transfer (or PIN prompt) → stays open while active/needing attention.
- [ ] Open the Shelf via **Ctrl+Shift+V** or tray **Open shelf**, then move the pointer away for >2 s → stays open until
  Esc, hotkey, tray toggle, or clicking outside (does **not** hover auto-close).
- [ ] Dashboard **Settings → Shelf**: turn **Open when the pointer rests at the top center** off → hovering immediately
  stops working without restart. Turn it back on, change the delay (e.g. `120` ms and `600` ms) and click **Save** →
  takes effect live and persists across agent restarts.

### Shelf window integration (WP-M2a)
The integrated shelf opens at the top center of the monitor **under the pointer** for every reveal: hotkey, tray,
arrival and drag mode. Where an item above says "primary monitor", expect the pointer's monitor instead. See
`docs/SPIKE_RESULTS.md` → *Shelf integration* for the scripted checks already run.
- [ ] Open the Shelf with the hotkey while typing in Notepad, then click the search field → the Shelf takes focus and
  the search caret blinks. Press **Esc** → the Shelf hides and Notepad has focus again with the caret where it was.
- [ ] Open the Shelf, then press **Ctrl+F** → the search field takes focus. Press the Shelf hotkey again → it closes and
  Notepad gets focus back. With the Shelf closed, **Ctrl+F** in a browser still opens the browser's Find.
- [ ] Focus the Shelf (click the search field), open a card's **Move to category** menu and press **Esc** → only the
  menu closes. Press **Esc** again → the Shelf closes. Do the same with the **+** add-category prompt.
- [ ] Search, select a card with the arrow keys and press **Enter** → the card is copied, the Shelf hides, and
  **Ctrl+V** in Notepad pastes it.
- [ ] With **Receive with LocalSend** off, drag a file to the top edge → the Quick Send box says "Turn on LocalSend in
  Shelf settings", and dropping on it shows that message instead of sending.
- [ ] With LocalSend on and a phone online, drop a file on Quick Send → progress shows in the Shelf, with **Cancel**
  while it sends and **Dismiss** when it is done. If the phone requires a PIN → a PIN field appears in the Shelf; a
  wrong PIN asks again.
- [ ] Receive a Quick Send item while the Shelf is closed → it slides in with the new card animating in. Leave the
  pointer outside → it hides after about 5 s. Hover it → it stays open.
- [ ] Drop a file over 50 MB on a category → the card points to the original file (nothing is copied into
  `<state>\shelf\`). A file under 50 MB → it is copied there.
- [ ] Quick Send card received from the phone → **Save** keeps it permanently (no countdown), and the file moves from
  Received\Temp to the Received folder. Delete a Quick Send card → its file in Received\Temp is gone.
- [ ] Task Manager → Details → **Memory (private working set)**. With the Shelf hidden after use, it is under 30 MB.
  With 50 image cards visible, it is under 90 MB.

### Phone receives from the Shelf (Cloudwind Android app)
Needs the paired phone with the Cloudwind app on the same home Wi-Fi as the PC, and a PC agent with the outbox
(`/lan/v1/outbox`). Item names and text never appear in logs above debug; `adb logcat -s CloudwindOutbox` shows counts.
- [ ] **App open = instant:** open Cloudwind on the phone, drop a photo on the Shelf's Quick Send box → within ~2 s a
  "Saved to Downloads" notification drops down and the photo is listed under **Sync → From your PC**.
- [ ] **App closed = within ~15 min on Wi-Fi:** swipe Cloudwind away, send a PDF → it arrives within about 15 minutes
  (sooner if you share something to the PC from the phone, which triggers a check right away). Turn Wi-Fi off and send
  again → nothing happens until the phone is back on home Wi-Fi.
- [ ] **Text Copy:** send a sentence → notification titled "Text from your PC" shows it; tap **Copy** (or the body) →
  the notification goes away and pasting in any app gives the exact text. Android 12 and older show a "Copied" toast;
  13+ show the system clipboard confirmation.
- [ ] **Link Open / Copy:** send a web link → **Open** (or tapping the body) opens it in the browser; **Copy** copies it.
- [ ] **File View:** tap **View** on an image, a video, a PDF and an APK → each opens in a suitable app (APK → the
  installer prompt). A type with no app opens the Downloads screen instead.
- [ ] **Downloads location:** the files are in the phone's `Download/` folder (Files app → Downloads) with their
  original names; sending the same name twice gives `name (1).ext`. Nothing is deleted from Downloads later.
- [ ] **Several at once:** send 3 items together → one heads-up, then the items are grouped under "From your PC · 3 items".
- [ ] **Big file resumes:** send a 1 GB video, turn phone Wi-Fi off halfway, back on → it continues (doesn't restart)
  and only appears in Downloads once complete. While incomplete it is not visible to other apps.
- [ ] **Duplicate protection:** block the ack (e.g. stop the PC agent right after the phone shows the notification, then
  start it again) → the item is not saved or notified a second time, and the PC's outbox empties on the next check.
- [ ] **Notifications off:** Android Settings → Apps → Cloudwind → Notifications off; send a text → no notification, but
  it is listed under **From your PC** with **Copy**, and the card says notifications are off with a **Turn On** button
  that opens the notification settings.
- [ ] **Low space:** fill the phone until under ~64 MB is free and send a big file → it isn't saved and isn't removed
  from the PC; after 3 tries one "Couldn't save something from your PC" notification appears. Free space → it arrives.
- [ ] **Cancelled on the PC:** start a big send, cancel it on the PC mid-way → the phone drops it without a notification
  and leaves no partial file behind.
