# Grain ↔ Slipstream clipboard contract (v1)

Grain is our own speech-to-text app. When Grain puts a dictation on the clipboard (usually so it can paste it into the focused app), it also adds a small, invisible **marker format** in the same clipboard write. Slipstream recognizes the marker and treats the item as a Grain dictation. There is no guessing from window titles, process names or timing, and the dictated text itself is never changed.

Both apps implement exactly this document. If either side needs a change, bump the version (`v2`) and keep reading `v1`.

## 1. Dictation marker

Write it **in the same clipboard transaction** as the text, so it can never end up attached to some other content.

| OS | Marker format name | How to write it |
|---|---|---|
| Windows | `Grain.Dictation.v1` | `RegisterClipboardFormatW(L"Grain.Dictation.v1")`. Inside the same `OpenClipboard` → `EmptyClipboard` → … → `CloseClipboard` session that sets `CF_UNICODETEXT`, also call `SetClipboardData` with this format. |
| macOS | `app.grain.dictation.v1` | Same `NSPasteboardItem` / same `clearContents` + `writeObjects` / `setData` call as the `public.utf8-plain-text` string. |
| Linux (X11/Wayland) | `application/x-grain-dictation-v1` | Offer it as an extra MIME target alongside `text/plain;charset=utf-8` / `UTF8_STRING`, from the same clipboard owner/offer. |

**Payload:** UTF-8 JSON, no BOM, under 1 KB. Unknown fields must be ignored.

```json
{ "v": 1, "id": "3f2b9c1e-…", "ts": 1765000000000 }
```

- `v` (number, required): always `1` for this version.
- `id` (string, required): a fresh random UUID per dictation. Slipstream uses it to drop duplicates (Grain may write the same dictation twice: once for the paste, once more if the user re-pastes).
- `ts` (number, required): Unix time in milliseconds when the dictation finished.
- Optional: `"lang": "en-US"`. Nothing else is needed. **Never put the transcript, audio, user names or paths in the payload.**

A plain marker is enough; there is no cryptographic signature. The worst a fake marker can do is file a clip into the Grain collection on the user's own machine, so signing would add complexity for no real protection.

## 2. Restoring the user's previous clipboard

Many dictation apps paste by putting the text on the clipboard, sending Ctrl+V / ⌘V, and then putting back what the user had copied before. Clipboard managers then see that "restore" as a brand-new copy, which is the duplicate and clutter problem we saw before.

When Grain restores the previous clipboard (or writes anything else transient), mark that write so clipboard managers skip it:

| OS | Mark the restore/transient write with |
|---|---|
| Windows | `ExcludeClipboardContentFromMonitorProcessing` (any data, e.g. a zero-length or 1-byte HGLOBAL). This is the standard Windows flag that clipboard managers, Slipstream included, already honour. Optionally also set `CanIncludeInClipboardHistory` = DWORD `0` so Win+V history skips it. |
| macOS | `org.nspasteboard.TransientType` (the nspasteboard.org convention honoured by Maccy, Paste, etc.) |
| Linux | `x-kde-passwordManagerHint` with value `secret` is the only widely honoured hint; also add `application/x-grain-transient-v1`, which Slipstream will honour. |

The restore write must **not** carry the `Grain.Dictation.v1` marker.

If Grain types the text directly with simulated keystrokes and never touches the clipboard, there's nothing for Slipstream to capture. That's fine: then the user simply doesn't get dictations in Slipstream. The clipboard path with the marker is the one this contract is for.

## 3. What Slipstream does with it

- Every clip carrying the marker goes into a built-in collection named **Grain**. The collection is created automatically the first time a dictation arrives. Its default pill colour is a cool slate (`#24323C`); the user can change it like any other collection's colour.
- Setting **"Keep Grain dictations out of All"** (on by default): marked dictations show only in the Grain collection, not in All or the type filters. Search still finds them. With it off, they also appear in All like any other clip.
- Duplicate `id`s within 10 minutes are ignored.
- Grain dictations are otherwise normal clips: copy, pin, star, send to phone, delete.
- If the user deletes or renames the Grain collection, Slipstream recreates or reuses the collection it remembers by an internal key, not by its name.

## 4. Testing together

With Slipstream running and clipboard capture enabled, you can simulate a Grain write on Windows:

```powershell
cargo run -p cloudwind-platform --example grain_fake_dictation -- "hello world"
```

This manual helper replaces the clipboard with the text and a fresh dictation marker. It does not paste or restore the clipboard.

1. Run Slipstream, then dictate in Grain into any text field.
2. Expected: one new clip appears in **Grain**, not in All (with the default setting), with the dictated text. The user's previous clipboard is **not** re-added as a new clip.
3. On Windows you can check the marker with any clipboard viewer (e.g. NirSoft InsideClipboard): the formats should include `Grain.Dictation.v1` next to `CF_UNICODETEXT`. The restore write should include `ExcludeClipboardContentFromMonitorProcessing`.
