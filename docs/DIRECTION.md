# Product direction

Last updated: 2026-12-04. Read this before making design decisions; prefer choices that keep these doors open.

## What Cloudwind is becoming

Cloudwind is turning into a **clipboard-first app with fast two-way phone ↔ PC transfer**:

1. **Clipboard and shelf first.** The shelf (History, Quick Send, categories, favorites) is the heart of the app.
2. **LocalSend-style transfer, both ways.** Phone → PC and PC → phone should be as fast and as simple as LocalSend:
   pair once (each device has a name you can set), then everything sent between paired devices is accepted
   automatically. On the phone, things from the PC arrive as a heads-up notification (Copy / Open / View).
3. **Shared categories (later).** A shelf category can be shared, so it shows up on the phone too and stays in sync both
   ways: adding to it on the phone adds it on the PC and vice versa. Sharing will likely be on by default for
   categories, with **private categories** that stay on the PC. History (the raw clipboard stream) probably stays
   PC-only or separate.
4. **Phone backup becomes an optional add-on.** The original Cloudwind feature (back up the whole phone to a folder on
   the PC, with the cloud inbox as fallback) stays, but as an extra on top of the two-way link, not the core.

## Implications for current work

- Treat the paired phone ↔ PC link as a general **two-way channel** (items, later category sync), not a one-way backup
  pipe. New endpoints and on-disk formats should be versioned and extensible.
- Speed on the LAN matters as much as LocalSend's. Don't add per-item round trips or double encryption on the LAN
  path without a reason.
- Don't build features that assume categories are PC-only or that the phone is upload-only.
- Shelf items need stable ids that can later be synced (avoid ids that only make sense in one SQLite file).
- Keep the phone side tiny: no always-running service; background work stays cheap.

Not decided yet: the sync model for shared categories (conflicts, deletes, offline edits), whether the cloud inbox
carries shared-category sync when away from home, and private-category UX.
