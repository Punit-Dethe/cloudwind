# Slipstream 1.1 backlog

The owner's list from 2026-12-05, right after the 0.1.0 draft release. This is a list of things to do, not a schedule: we pick items one by one and plan them in rounds. Keep each item to what was asked (see "no unrequested features").

Status key: `todo` · `research` · `decided` · `parked`

## Desktop: notifications and sending

| # | Item | Status |
|---|------|--------|
| D1 | **Receive notch.** When something arrives (e.g. from the phone), a small notch drops down at the top: "Received from <device name>", with an animated tick, then it slides away. It must **not take keyboard focus**. Clicking it expands to the full shelf. | todo |
| D2 | **Sent notch.** The same small notch for a finished send: "Sent to <device name>" with a tick. | todo |
| D3 | **Close while sending.** Once something is queued in Quick Send (right-click → send, drag-to-send, any path), the user can close the shelf and walk away. The send carries on in the background. When it finishes, the D2 notch shows and the item settles back flat. Check first whether the shelf really refuses to close today while a send is queued. | todo |

## Desktop: shelf and preview

| # | Item | Status |
|---|------|--------|
| S1 | **Drag out of preview.** When an image (or any item) is dragged out of the preview panel, hide the preview as soon as the drag starts, so it doesn't cover the drop target. | todo |
| S2 | **Preview zoom.** Zoom in and out of an image with the scroll wheel or touchpad pinch, while the pointer is over the image. Watch memory: zooming needs a sharper decode than the panel-size raster, so cap it and free it when the preview closes. If it can't be done cheaply, say so. | todo |
| S3 | **"Save to device" hover button on received Quick Send items.** Show an icon on hover, only for items that came in, so saving doesn't need the right-click menu. Order: the new save icon in the middle, clipboard at the far right. | todo |
| S4 | **Bug: unstarring.** Star an item, then unstar it, and the right-click menu still treats it as starred: "Save to device" disappears. Unstarring must fully restore the item's normal state and menu. | todo |
| S5 | **Right-click menu can extend past the shelf window.** Keep the menu opening at the cursor. With many categories it may grow beyond the shelf (max height, then scroll) instead of being cramped inside it. Report the cost first. Slint's own popups stay inside their window, so this probably needs a separate small window or a temporarily larger canvas (the preview already uses the larger canvas). | research → todo |
| S6 | **"+" category auto-scroll.** When the category row is already full and the user presses "+", scroll so the new category's input is in view. Today it lands off-screen. | todo |
| S7 | **Right-click menu on shelf category pills:** Delete category, and the Private toggle. | todo |
| S8 | **Category colours.** Each category can have a colour: 6 colours × 2 shades each. One shade is muted (like the reference screenshot: blue "Colors", red "Email templates", green "Assets"). The other is the Material You–style tone of the same hue. | todo |
| S9 | Ctrl+1/2/3 badges on cards: **keep as they are.** The owner decided they look fine and stay always visible. Ctrl stays the modifier, since the shelf has focus while open. | decided |

## Phone (Android)

| # | Item | Status |
|---|------|--------|
| P1 | **Send button:** a large "+" or send button fixed bottom-right (like Google Drive) to pick any file(s) and send them. Files only, no text sending for now. | todo |
| P2 | **Add inside a category:** a "+" at the bottom of a category or collection screen adds a picked file to that category. | todo |
| P3 | **Theme setting:** rename "Dark OLED" to plain "Theme", with Dark / Light options. *Confirm whether a real light mode should be built, or only the label changes.* | todo |
| P4 | **Persistent notification:** use the Slipstream logo instead of the download icon. Change the text to something like "Slipstream is connected to <device>" instead of "Ready to receive from <device>". | todo |

## Research

| # | Item | Status |
|---|------|--------|
| R1 | **Receiving on Android without a constant notification.** All we need is a "ping" that wakes the app so it can receive. Survey how other apps do this (e.g. high-priority push messages, Bluetooth LE / companion-device presence, Nearby-style wake-ups, scheduled or exact work), with the trade-offs: battery, Google Play services dependency, reliability, and our "cloud is backup only" rule. | research |
| R2 | **Multiple copy / multiple paste.** Study how Supaste handles copying several items and pasting them in sequence (paste stack / queue), and propose the simplest version for Slipstream. | research |
| R3 | **Image OCR.** Use the operating system's built-in OCR. Far future; don't plan it now. | parked |
