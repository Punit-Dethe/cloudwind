# Clipboard source attribution on Windows

## Implementations reviewed

| Manager | Attribution, storage and exclusions | Search and presentation |
| --- | --- | --- |
| Ditto | Resolves the clipboard owner PID and samples a top-level window title. Falls back to foreground process/title if it cannot resolve a process name. That result drives inclusion/exclusion rules, and a timer defers clipboard reading, so attribution and payload sampling can see different updates. No general background-write detection or per-app icon store is evident in this path. Honors Viewer Ignore and optionally Monitor Exclusion in the inspected handler. | App wildcard rules are for capture. The inspected handler does not establish app chips or per-clip icon extraction. [Viewer implementation](https://github.com/sabrogden/Ditto/blob/master/src/ClipboardViewer.cpp) |
| CopyQ | The Windows backend checks clipboard sequence numbers and converts four Windows exclusion formats into hidden status, including either zero-valued DWORD. The monitor can attach a separately updated active-window title as item metadata, with a configurable owner-update interval. Its owner MIME marker identifies CopyQ's own writes. Hidden and secret signals have distinct handling. This is neither a proof of user input nor a Win32 owner-to-icon pipeline. | Commands can match window titles and filter available MIME data. Per-app icon caching is absent from the inspected capture path. [Windows backend](https://github.com/hluk/CopyQ/blob/master/src/platform/win/winplatformclipboard.cpp), [monitor](https://github.com/hluk/CopyQ/blob/master/src/app/clipboardmonitor.cpp), [rules](https://github.com/hluk/CopyQ/blob/master/docs/writing-commands-and-adding-functionality.rst), [security](https://github.com/hluk/CopyQ/blob/master/docs/security.rst) |
| ClipboardFusion | Vendor documentation exposes app exceptions and clipboard format/value rules. Source timing, background-write detection, persisted attribution fields, standard-marker defaults and icon extraction/caching are unpublished in the inspected material. | History manager, text/image/HTML-color previews and configurable trigger rules are documented. Double-copy gating is an optional trigger mode. [Help](https://www.clipboardfusion.com/Help/?PDF=1) |
| Windows 11 Win+V | Microsoft documents separate local history and cloud opt-outs. Internal attribution APIs, timing, programmatic writer detection, storage fields and icon extraction are unpublished. Viewer Ignore is a third-party convention. | Documented Win+V workflow supports picking, pinning and deleting text, HTML and bitmap history. The workflow does not document app chips or app search. [Using the clipboard](https://support.microsoft.com/en-us/windows/apps/using-the-clipboard), [format semantics](https://learn.microsoft.com/en-us/windows/win32/dataxchg/clipboard-formats) |
| Maccy | Polls pasteboard change count and assigns the frontmost app's bundle identifier at sampling time. Focus can change during the polling interval. Skips auto-generated, concealed and transient types and supports ignored bundle IDs. The capture code stores the bundle ID, with no window title or per-item app image there. | Searchable history and application identity are useful patterns. Win32 API and exclusion names do not apply to its AppKit backend. [Capture source](https://github.com/p0deje/Maccy/blob/master/Maccy/Clipboard.swift), [manual](https://maccy.app/documentation/) |
| Raycast | The public manual documents configurable app exclusions and Universal Clipboard handling. Sampling, attribution storage, icon extraction and Win32 marker enforcement are unspecified. | Search by entry name and a keyboard type picker for text, images, files, links, emails and colors. Optional OCR. [Manual](https://manual.raycast.com/clipboard-history) |
| Paste | Vendor documents that screenshot attribution can differ from the visible app. The sampling API, writer detection, stored metadata and icon cache are unpublished. | App, type, pinboard and date filters, suggestions in the search field, combinable filters and image OCR. [Search and filters](https://pasteapp.io/help/search-and-filters) |
| Clipy | The current SQLite repository saves content-derived title and payload identity, pasteboard types, OCR text and a device identifier. The legacy Realm record likewise lacks app attribution. Those files do not establish an attribution, writer detection or icon cache mechanism. Win32 markers are outside its macOS implementation. | Menu-based history grouped with snippets. The repository can store OCR text and lazily load thumbnail assets. [Repository](https://github.com/Clipy/Clipy/blob/master/Clipy/Sources/Repositories/PasteboardHistoryRepository.swift), [record](https://github.com/Clipy/Clipy/blob/master/Clipy/Sources/Database/Realm/CPYClip.swift), [project](https://github.com/Clipy/Clipy) |
| Alfred | Vendor documents ignored applications and automatic clipboard history for supported types. Its attribution sampling, detection, metadata storage and icon lookup are unpublished. Win32 markers do not apply. | Searchable viewer for text, images and file links. [Clipboard history](https://www.alfredapp.com/help/features/clipboard/) |

## Windows decisions

`WM_CLIPBOARDUPDATE` is posted and the clipboard is a live slot. Sample foreground context at notification time and the owner under the clipboard lock. Guard against changes during acquisition using sequence numbers. `GetClipboardOwner` reports the owner window set by the writer after emptying the clipboard. Null ownership is possible. `GetOpenClipboardWindow` reports the transient locker, which can be a reader or Cloudwind itself. A matching owner and foreground process is evidence for attribution. For legacy packaged windows, a foreground application frame can corroborate a child process with a valid AppUserModelID. These signals describe process ownership and focus. Background helpers, ownerless writes, inaccessible processes and superseded samples can use Clipboard. Copies made just before a focus switch can also end up neutral. Windows provides no general origin bit for a synthetic write in the foreground process itself. [Clipboard operations](https://learn.microsoft.com/en-us/windows/win32/dataxchg/clipboard-operations), [owner API](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getclipboardowner), [locker API](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getopenclipboardwindow).

`FileDescription` from the executable's localized version resource gives classic apps a readable label. The Shell's AppsFolder entry can resolve an accessible AppUserModelID to its installed name and package artwork, including Windows' asset selection. `SHGetFileInfo` returns an icon handle using Shell file-icon rules. `ExtractIconEx` extracts embedded icon resources and lacks package namespace support. Reuse Cloudwind's `IShellItemImageFactory` path for both executable and AppsFolder icons. Cache at one small size by executable or AUMID. [Version info](https://learn.microsoft.com/en-us/windows/win32/api/winver/nf-winver-verqueryvaluew), [Shell image factory](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nn-shobjidl_core-ishellitemimagefactory), [AppsFolder identifiers](https://learn.microsoft.com/en-us/windows/configuration/store/find-aumid).

Cloudwind already checks all four formats while locked, skips self-write markers, and intentionally treats upload-only zero as a conservative local opt-out when the history flag is absent. An explicit history one overrides upload zero. The monitor exclusion and Viewer Ignore markers win by presence. Existing tests cover the precedence. The audit calls out the difference between Cloudwind's compatibility rule and Microsoft's separate semantics.

| Decision | Adopt or defer | Reason |
| --- | --- | --- |
| Reconciled clipboard owner and foreground PID | Adopt | A background writer must never inherit the focused app's identity. |
| Drag source | Adopt as best effort | OLE's target interface omits the source process. Snapshot the external foreground app at accepted drag entry and exclude Cloudwind itself. |
| Friendly name and Shell icon | Adopt | Resolve on the capture worker and use a bounded cache. |
| Additive icon table | Adopt | Share identical app artwork across items, retain v6 artwork and avoid persisting executable paths. |
| App-name search and existing type filters | Adopt | Reuse indexed search and library kind filters. Support a typed kind prefix in shelf search. |
| Phone and ambiguous sources | Adopt | Use device labels for imports and Clipboard when the writer cannot be established. |
| Foreground fallback, window titles, keyboard hooks | Skip | They can misattribute automation, disclose document titles or add always-on work. |
| App chips, OCR, password features and app-directory watchers | Defer | Existing search and bounded on-demand artwork provide the needed lookup with less UI scope and memory. |

---

## Can we know WHO wrote to the clipboard? (Cross-OS analysis)

Attribution reliability varies sharply across operating systems because desktop windowing systems were designed around clipboard *data transfer*, not writer *auditing*.

### Windows

Windows is the only mainstream desktop OS that exposes a kernel-backed clipboard owner handle to unprivileged applications, though even on Windows it has strict limits:

- **`GetClipboardOwner()`**: returns the `HWND` associated with the last `EmptyClipboard()` call (i.e. the window passed to `OpenClipboard(hwnd)`). Passing that `HWND` to `GetWindowThreadProcessId` identifies the owning process PID even when the writer used OLE (`OleSetClipboard`), because `ole32.dll` creates its hidden `CLIPBRDWNDCLASS` window inside the calling process. However, `GetClipboardOwner()` returns **`NULL`** whenever:
  1. the writer called `OpenClipboard(NULL)` followed by `EmptyClipboard()` (officially discouraged by MSDN for `SetClipboardData`, yet widely done in practice by scripts and cross-platform clipboard libraries such as `arboard` / `clipboard-win`), or
  2. the owning window (or short-lived helper process, e.g. `clip.exe`) was destroyed after placing data on the clipboard.
- **`GetOpenClipboardWindow()`**: returns whichever window currently holds the transient clipboard lock (`OpenClipboard`..`CloseClipboard`). By the time `WM_CLIPBOARDUPDATE` is delivered to listeners, the writer has already called `CloseClipboard()`, so `GetOpenClipboardWindow()` is either `NULL` or another *reader* (such as Windows Clipboard History or Cloudwind itself). It cannot identify the writer.
- **Timing at `WM_CLIPBOARDUPDATE` and `GetClipboardSequenceNumber()`**: `WM_CLIPBOARDUPDATE` is posted asynchronously. A single user copy can advance `GetClipboardSequenceNumber()` multiple times:
  - **Gecko browsers (Firefox, Zen, LibreWolf)** call `OleSetClipboard(dataObj)` and then immediately call `OleFlushClipboard()` on Windows 11 22H2+ for text/HTML copies (`widget/windows/nsClipboard.cpp`, Mozilla Bug 1774285 workaround for Windows Suggested Actions UIA hangs). `OleFlushClipboard()` re-opens the clipboard, renders all delayed formats, and increments the sequence number while keeping the same `CLIPBRDWNDCLASS` owner.
  - **OLE delayed rendering (`WM_RENDERFORMAT`)**: if another clipboard listener opens the clipboard first and requests a delayed format, rendering that format also increments `GetClipboardSequenceNumber()`.
  - Sampling `GetClipboardOwner()` both before and under the `OpenClipboard()` lock distinguishes a same-owner sequence advance (OLE flush / delayed render) from a genuinely different writer replacing the clipboard during retry.
- **Can a `NULL`-owner writer be identified?** Not from an unprivileged user-mode process.
  - `GetWindowThreadProcessId(NULL)` returns nothing.
  - `GetClipboardSequenceNumber()` is a bare 32-bit counter with no PID or token metadata.
  - **ETW / `Microsoft-Windows-Win32k`**: kernel-level ETW sessions (and EDR/auditing hooks) can observe Win32k syscall activity, but starting or subscribing to kernel/Win32k ETW traces requires administrator privileges (or `Performance Log Users` / `SeSystemProfilePrivilege`) and continuous event-stream overhead—out of bounds for Cloudwind's unprivileged, memory-first agent.
- **Multi-process apps and helpers**: even with a valid owner window, a writer's clipboard PID can differ from `GetForegroundWindow()`'s PID in multi-process apps (same executable image or same packaged AUMID) or same-directory helper processes (e.g. `plugin-container.exe` under `zen.exe`). Matching by PID, `ApplicationFrameWindow` child hosting, normalized exe path, AUMID, or same-folder parent/child (excluding generic brokers and OS shells like `explorer.exe` / terminals) preserves accurate attribution without allowing unrelated background writers to borrow focus.

### Speech-to-text (STT) tools

Dictation tools insert transcripts into whatever editor currently has keyboard focus, using one of two mechanisms:

1. **Direct input / accessibility injection (no clipboard traffic)**:
   - **Windows Voice Typing (`Win+H`)** runs via Windows' built-in Text Input Host (`TextInputHost.exe`) and the Text Services Framework / input stack. It streams text straight into the focused control without touching the clipboard, so clipboard managers never see it.
2. **Clipboard write + synthetic paste (`Ctrl+V` / `Cmd+V`), often with restore**:
   - **Wispr Flow** (Windows/macOS) and similar native/Electron dictation helpers keep keyboard focus in the target editor (using a `WS_EX_NOACTIVATE` or background pill). When accessibility insertion is unavailable or for longer transcripts, they write the transcript to the clipboard from the background process and synthesize `Ctrl+V` (sometimes restoring the previous clipboard afterward).
   - **Superwhisper** (macOS) similarly transcribes locally or via cloud and pastes through `NSPasteboard` + simulated `Cmd+V` (with optional pasteboard restoration).
   - **Attribution consequences**:
     - If a Windows STT tool uses `OpenClipboard(NULL)` (common in cross-platform clipboard libraries), `GetClipboardOwner()` is `NULL` -> Cloudwind records the neutral `"Clipboard"` source.
     - If a Windows STT tool uses its own hidden window or `OleSetClipboard`, `GetClipboardOwner()` points to the STT PID while `GetForegroundWindow()` is the user's editor -> Cloudwind's owner-vs-foreground corroboration prevents misattributing the transcript to the editor and marks it `"Clipboard"`. (Trusting a non-foreground `GetClipboardOwner()` directly could identify such tools on Windows, at the cost of also attributing background sync/automation helpers; today Cloudwind keeps background writers neutral and lets users route `"Clipboard (unknown app)"` explicitly as best-effort.)
     - On macOS, unless the STT tool attaches `org.nspasteboard.source` or `org.nspasteboard.TransientType`, frontmost-app polling misattributes the transcript to the target editor.

### macOS

- **No owner API**: `NSPasteboard` exposes no writer PID, window, or bundle identifier. Apps poll `NSPasteboard.general.changeCount` on an interval (typically 200–500 ms).
- **Frontmost-app heuristic**: managers (Maccy, Raycast, Paste) read `NSWorkspace.shared.frontmostApplication` when `changeCount` changes. This is purely best-effort: fast focus switches between poll ticks or background writers (STT tools, scripts, Universal Clipboard) are misattributed to whatever app happens to be frontmost.
- **`nspasteboard.org` voluntary markers**: cooperative apps attach marker UTI types to the pasteboard item:
  - `org.nspasteboard.source` — UTF-8 bundle identifier of the originating app (the only reliable way for a background writer on macOS to identify itself).
  - `org.nspasteboard.TransientType` — ephemeral data (e.g. text expanders, STT paste-and-restore) that clipboard managers should ignore.
  - `org.nspasteboard.ConcealedType` — sensitive data (password managers) that must not be persisted.
  - `org.nspasteboard.AutoGeneratedType` — programmatic writes not explicitly copied by the user.

### Linux

- **X11**: `XGetSelectionOwner(display, CLIPBOARD)` (driven by `XFixesSelectionNotifyEvent`) returns the `Window` owning the `CLIPBOARD` selection. Reading the EWMH `_NET_WM_PID` property on that window (or its client leader) yields the PID when the toolkit sets it. It is still best-effort: `_NET_WM_PID` is voluntary, remote X clients have non-local PIDs, and CLI tools (`xclip`, `xsel`) often fork or omit `_NET_WM_PID`.
- **Wayland**: `zwlr_data_control_manager_v1` (`wlr-data-control`) and the standardized `ext-data-control-v1` protocol **deliberately omit the source PID and app ID** as part of Wayland's inter-client security isolation. Clients only receive a `data_offer` with MIME types and read bytes from an anonymous pipe. Identifying the clipboard writer natively on Wayland is impossible without a compositor-specific private extension (only legacy XWayland clients remain inspectable via X11).

### Summary: what is portable, Windows-only, or best-effort

| Capability | Classification | Notes |
| --- | --- | --- |
| Content kind detection, deduplication, sequence/change-count tracking | **Platform-agnostic** | Pure logic in `cloudwind-shelf-core`; no OS identity assumptions. |
| Privacy & exclusion marker formats | **Platform-agnostic policy, OS-specific names** | Windows clipboard exclusion formats; macOS `org.nspasteboard.{Concealed,Transient,AutoGenerated}Type`. |
| Per-app capture routing rules (app key + `"Clipboard (unknown app)"`) | **Platform-agnostic** | Keyed by an opaque normalized app identity (`exe:...`, `aumid:...`, future `bundle:...`) plus an explicit unknown-source fallback. |
| Corroborated owner-PID attribution (`GetClipboardOwner` + `GetForegroundWindow`), multi-process exe/AUMID/helper matching, Shell icon & friendly name | **Windows-only (unprivileged)** | Strongest guarantee available without elevation; never misattributes background writers to the focused app. |
| Identifying `OpenClipboard(NULL)` / exited writers on Windows, background STT tools, macOS frontmost-app polling, X11 `_NET_WM_PID`, Wayland native clients | **Best-effort / unobservable** | No unprivileged OS API identifies `NULL`-owner Windows writes or Wayland selection sources; macOS polling and X11 properties are heuristic/voluntary. |

