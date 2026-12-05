# R2: Multiple copy / multiple paste

5 December 2026 · Research for roadmap item R2 ([ROADMAP-1.1.md](../ROADMAP-1.1.md)). No code changes.

## TL;DR

- There are three patterns in the wild:
  1. **Merge-paste:** select several items and they go onto the clipboard as *one* item (Ditto, CopyQ, Supaste
     "Multi-Clip Copy", Paste "Paste All").
  2. **Paste stack / queue:** each Ctrl/Cmd+V pastes the next item (Paste, Maccy PR, Pastebot, Raycast
     "Paste Sequentially").
  3. **Auto-typed sequence:** the manager sends paste keystrokes item by item. Maccy's maintainers call the
     timing "very brittle".
- **Recommendation for Slipstream: merge-paste only.** Ctrl+click (or Shift+click) cards in the shelf, then
  press Enter or Ctrl+C. The selected items go on the clipboard **as one entry** in on-screen order (text joined
  with line breaks, files and images as one file list). The shelf closes and hands focus back as it does today,
  and the user presses Ctrl+V once. No keystroke injection, no global keyboard hook, no clipboard restore.
  Effort: about 1–2 days, mostly UI (selection highlight + order badge) and one platform function.
- **Not now:** a paste queue (it needs a global Ctrl+V hook and a "stack mode"). If the owner later wants
  sequential paste, the cheapest add-on is described at the end.

## What Supaste does

Supaste's site documents one multi-item feature, **"Multi-Clip Copy"**: "Copy multiple items from different apps
and content types into one combined clip card", then "paste everything together anywhere, anytime". It doesn't
document a shortcut, ordering, separators, or what happens when text is mixed with images or files. Its other
shortcuts are single-item: **Ctrl+Cmd+V** opens the picker and **Ctrl+Cmd+0–9** recalls one of the last 10
clips. No paste stack, queue, sequential paste or paste-all is documented. A maker comment on Product Hunt lists
"bulk copy" as upcoming.
Sources: [supaste.com](https://supaste.com) · [Product Hunt](https://www.producthunt.com/products/supaste).
*Couldn't verify:* how the combined card actually pastes (separator, formats). The App Store ID we tried
(id6755625281) is a different app.

So Supaste's model is **merge-paste** (pattern 1). That's also the simplest one for us.

## How the others do it

| App | Pattern | How it works | Mixed images/files | Source |
|---|---|---|---|---|
| **Paste** (pasteapp.io) | Stack + Paste All | Shift+Cmd+C starts a stack, or you select items and choose "Create Stack". Each Cmd+V pastes the top item, which "leaves the stack, and the next one moves up". Rows can be reordered or reversed, and double-click pastes out of turn. **Paste All** (Ctrl+Opt+Cmd+V): "Text items land one per line". The panel closes after the last item, and closing it early empties the stack. | Images can join the stack. Paste All behaviour for non-text isn't documented. | [help](https://pasteapp.io/help/using-paste-stack) · [updates](https://pasteapp.io/updates) |
| **Maccy** | Stack (PR, not shipped) | Cmd+click to multi-select, with the selection order shown next to each item. The first item is copied, then a **global Cmd+V listener** (needs Accessibility permission) copies the next one after each paste. Any other copy discards the stack. A maintainer tried a newline separator as an extra transient paste: "manually waiting 50ms but this is very brittle." | n/a | [PR #1206](https://github.com/p0deje/Maccy/pull/1206) · [issue #239](https://github.com/p0deje/Maccy/issues/239) |
| **Raycast** | Sequential | The "Paste Sequentially" command pastes the next older history item on each run. It resets after a timeout (30 s / 1 min / 3 min) or when a new copy arrives. "Add a new line after pasting text" is on by default. | Each item pastes with all of its captured formats. | [manual](https://manual.raycast.com/clipboard-history) |
| **Windows Win+V** | None | One item per pick. 25 entries, 4 MB per item. Text, HTML and bitmap only (no files). | n/a | [Microsoft support](https://support.microsoft.com/en-us/windows/apps/using-the-clipboard) |
| **Ditto** (Windows) | Merge-paste | Select several clips and press Enter: one combined clipboard payload, then a single Ctrl+V into the previous window. Text uses a configurable **multi-paste separator** and an optional reverse order. Files are merged into **one `CF_HDROP`**. Images can optionally be stitched into one bitmap (horizontal/vertical). In plain-text mode, file lists become paths. Paste mechanism: remembers `GetForegroundWindow()`, re-activates it (`AttachThreadInput` + `SetForegroundWindow`, foreground-lock timeout set to 0), waits until it's foreground, sleeps a configurable delay, then sends Ctrl+V with `keybd_event`. It does **not** restore the previous clipboard (only its separate "copy buffers" feature does). | Merged HDROP; images stitched or dropped | [OleClipSource.cpp](https://github.com/sabrogden/Ditto/blob/master/src/OleClipSource.cpp) · [ExternalWindowTracker.cpp](https://github.com/sabrogden/Ditto/blob/master/src/ExternalWindowTracker.cpp) · [SendKeys.cpp](https://github.com/sabrogden/Ditto/blob/master/src/SendKeys.cpp) · [ProcessPaste.cpp](https://github.com/sabrogden/Ditto/blob/master/src/ProcessPaste.cpp) · [Copy Buffers](https://github.com/sabrogden/Ditto/wiki/Copy-Buffers) |
| **CopyQ** | Merge-paste | "If you select more items and press Return, just the concatenated text of selected items is put into the clipboard." Optional "Paste to current window" sends **Shift+Insert** to the previous window. Ctrl+Shift+R reverses the order of the selection. | Text only for multi-select | [FAQ](https://copyq.readthedocs.io/en/latest/faq.html) · [keyboard](https://copyq.readthedocs.io/en/latest/keyboard.html) |

**Takeaways**
- The two mature Windows managers (Ditto, CopyQ) both chose **merge-paste**, and it's one clipboard write.
- Stacks need either a global paste hook (Maccy, Paste) or a dedicated command per step (Raycast), plus
  extra state ("stack mode", reset rules, what a new copy does). That's more than the owner wants for 1.1.
- Nobody we checked restores the previous clipboard after a normal paste (Ditto restores only for its copy
  buffers).

## Slipstream today (what we build on)

- While the shelf is open it holds keyboard focus. Closing it (`Host::hide` in `shelf_ui.rs`) calls
  `SetForegroundWindow(previous)` to give focus back to the app the user came from.
- **Enter / Ctrl+1..9 / double-click copy one item and close the shelf.** `pick_focused` in
  `cloudwind-shelf-ui/src/lib.rs` → `ShelfApi::copy_to_clipboard`. The user then presses Ctrl+V themselves.
  **Slipstream never injects keystrokes today.**
- Ctrl+click and Shift+click selection **already exists in the controller** (`Selection::click` and
  `ordered_selected_ids` in `adapter.rs`), but the batch UI was removed. `pick_focused` already collects the
  ordered selection and then copies only `ids.first()`.
- `cloudwind_platform::set_clipboard_files(&[PathBuf])` already writes a multi-path `CF_HDROP`.
- Items are text, link, hex colour or file (images are stored as files).

## Proposal: "Select a few, copy once"

### UX

1. In the open shelf, **Ctrl+click** cards to add or remove them, or **Shift+click** for a range. This matches
   Explorer and the controller's existing behaviour. Selected cards get the existing focus ring plus a small
   order badge (1, 2, 3…) in the corner. The badge shows the **paste order, which is the on-screen order**
   (left to right) and not click order. That keeps it predictable and needs no reorder UI.
2. Press **Enter** or **Ctrl+C**, or right-click → **Copy N items**. The combined item goes on the clipboard, the
   shelf closes, and focus returns to the previous app, as a single copy does today. A toast or the D2 notch
   style is *not* needed.
3. The user presses **Ctrl+V once**. Everything lands in one go.
4. **Ctrl+1..9 is unchanged**: it still copies that one card (and clears the selection). Esc or a plain click
   clears the selection.
5. No new setting. The separator is a **line break** (`\r\n`), the de facto default (Paste, CopyQ, Raycast).

That's the whole feature. No stack mode, no queue panel, no new hotkey.

### What goes on the clipboard

| Selection | Clipboard | Notes |
|---|---|---|
| Only text / links / colours | `CF_UNICODETEXT`: items joined by `\r\n` | Links paste as their URL text, colours as their hex. |
| Only files / images | One `CF_HDROP` with every path | Explorer, chat apps and mail paste all files at once. Uses the existing `set_clipboard_files`. |
| Mixed text + files | **Both formats in one write**: `CF_HDROP` (files) + `CF_UNICODETEXT` (text joined) | The target picks the format it understands: Explorer takes files, a text box takes the text. Show a toast "Copied N items (text and files)". Rejecting mixed selections is the simpler alternative if the owner prefers. |
| One item | Exactly today's single-item path | No behaviour change. |

- Image items paste as **files**, as single-image copies do today. We don't stitch bitmaps (Ditto's option)
  and don't put several `CF_DIB`s (Windows has one bitmap slot).
- Expired or missing files are skipped. If nothing is left, show the existing "File is unavailable" error.
- Our own write is already tagged so capture ignores it. The combined copy must **not** create a new History
  item (same rule as today's single copy).
- Size cap: text over the existing 1 MiB item limit still copies (the clipboard has no such limit), but cap
  the joined text at something sane, for example 16 MiB, and refuse with a toast above it.

### Windows mechanics

- **One `OpenClipboard` / `EmptyClipboard` / `SetClipboardData`×2 / `CloseClipboard`.** This is an extension of
  `set_clipboard_formats` in `cloudwind-platform` (new `set_clipboard_mixed(text, paths)`).
- **Focus handoff:** unchanged. `hide()` restores `previous` with `SetForegroundWindow`. Because the user presses
  Ctrl+V, we don't need the foreground-lock workarounds Ditto uses (`AttachThreadInput`, lock-timeout tweaks,
  wait loops).
- **No `SendInput`, no clipboard restore.** The clipboard holds the combined item afterwards, just as it holds
  the single item after Ctrl+N today. That's what Ditto and CopyQ do.

### Edge cases

- **Elevated target window** (admin app): unaffected, because we don't inject input. Injection into a
  higher-integrity window is blocked by UIPI; that's another reason not to auto-paste.
- **Clipboard busy** (another app holds it open): existing "Clipboard is busy" error.
- **Selection across tabs/search:** the selection is cleared on tab change or search, as today.
- **Very large file selections:** HDROP is just paths, so it's cheap. Pasting is the target app's job.
- **RAM:** joined text is built once and freed after `SetClipboardData`. Nothing stays resident.

### Effort

About **1–2 days**:
- UI: show selection state and order badges on cards (`card.slint`), plus a "Copy N items" menu entry.
- Controller: `pick_focused` copies *all* `ordered_selected_ids` instead of the first.
- `ShelfApi::copy_items_to_clipboard(&[ItemId])` builds the text and path lists.
- Platform: `set_clipboard_mixed` (text + HDROP in one write) plus a unit test next to the existing clipboard
  tests.
- Tests: order, text-only, files-only, mixed, expired item skipped, no History echo.

## Not recommended now (for the record)

- **Paste stack (Paste/Maccy style):** it needs a global low-level keyboard hook (`WH_KEYBOARD_LL`) to notice each
  Ctrl+V and then swap the clipboard to the next item. That's racy: the target app may read the clipboard after
  we've already swapped it, and Maccy hits the same problem. It also needs stack-mode state, a reset rule and a
  UI showing what's next. About 1 week plus a long tail of per-app bugs.
- **Auto-typed sequence** (`SendInput` Ctrl+V per item with clipboard swaps): needs per-app delays, fails on
  elevated windows, and has to restore the clipboard afterwards. Maccy calls it "very brittle".
- **Auto-paste after pick** (Ditto/CopyQ "paste into previous window"): a separate, single-item feature. It
  wasn't asked for. Don't bundle it.

If the owner later wants *sequential* paste, the cheapest version is a **"Paste next" global hotkey** (like
Raycast's "Paste Sequentially"): each press copies the next selected item and sends one Ctrl+V. That keeps
input injection to an explicit user keystroke and avoids a keyboard hook. Estimate 2–3 days on top of this proposal.
