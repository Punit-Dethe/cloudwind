# Cloudwind Sync & Connectivity Reliability Audit

> **Scope:** LAN-only connectivity and sync between the Windows PC agent (`crates/cloudwind-agent`, `crates/cloudwind-shelf-core`) and the paired Android app (`android/core`, `android/app`): pairing/revocation, Quick Send (PC↔phone), shared categories (two-way Shelf mirror), phone share sheet, PC outbox, opt-in Instant Receive, and WorkManager fallback.
> **Exclusions:** Cloud backup (`SyncRunner` / Cloudflare Worker) is strictly for phone backup and out of scope except where shared code touches LAN. `crates/cloudwind-localsend`, `localsend_glue.rs`, and `ui.html` are excluded (being removed in parallel). No new product features; priorities are **1. runtime memory, 2. speed, 3. binary size**.
> **Baseline audited:** `claude/clever-noether-4ty5oc` (`HEAD 251cca5`).

---

## Executive Summary

Cloudwind's LAN transport foundations are unusually clean for a small footprint: pinned self-signed TLS (`lan_http.rs`), monotonic SQLite revision + trigger-driven deltas (`sqlite/sync.rs`), HTTP `Range` resume for large downloads (`outbox.rs`, `ShelfCache.kt`), and `client_id` idempotency on category/item creation (`shelf_sync.rs`).

However, our code audit and empirical regression tests uncovered **9 P0 reliability defects** (permanent queue jams, silent data loss on category race, cross-PC data leakage across unpair, unbounded server body drain on `413`, HTTP `500` on deleting promoted Quick Send items, missing integrity checks on PC→phone transfers, and multi-phone outbox clobbering) plus **11 P1 user-visible defects** (no shared-category push under Instant Receive, broken IP-change recovery without mDNS/UDP discovery, VPN routing mismatch, silent "Sync Clips Now" no-ops, and 50 MiB whole-file RAM buffering on PC capture).

---

## Part A — How Established Tools Do It

### 1. Peer Comparison Matrix

| Tool | Trigger / Sync Timing | Conflict & Change Model | Offline Queue & Resume | Size Policy & Fetch | Discovery & Reconnect | Channel Security & Revocation |
|---|---|---|---|---|---|---|
| **LocalSend** | Manual sender-initiated push (`POST /prepare-upload` → `/upload`); no background sync. | Stateless transfers; no shared store or conflict resolution. | No offline queue; no mid-file byte resume in v2.x (pull + `Range` proposed for v3). | No hard file cap (streams over HTTP/2/1.1); receiver accepts/declines upfront. | UDP multicast `224.0.0.167:53317` + HTTP subnet scan fallback; Windows Firewall blocks port `53317` (`WSAEACCES`/10013). | Self-signed HTTPS TLS with SHA-256 cert fingerprint pinning; ephemeral session tokens. |
| **KDE Connect / GSConnect** | Immediate push on clipboard change (`kdeconnect.clipboard` JSON packet); file push opens dedicated TCP payload socket. | Clipboard uses `updateTimestamp` (ms) to suppress echo loops; no offline merge or tombstones. | None; drops packets when unreachable; no partial file resume. | No hard file limit; clipboard text sent inline; files streamed on separate TCP port (`1714–1764`). | UDP broadcast port `1716` + mDNS fallback; persistent TLS TCP with `TCP_KEEPIDLE = 30s`; Android `connectedDevice` FGS. | TOFU self-signed X.509 cert pinning; unpairing deletes peer cert and closes socket immediately. |
| **Sefirah** | Immediate push over persistent TLS socket (`NetworkService` sticky `connectedDevice` FGS); explicit clipboard/file/notification handlers. | Live event stream; clipboard loop guard; no CRDT or multi-day offline mirror. | Live session oriented; reconnects automatically on Wi-Fi change; battery optimization exemption documented. | Streams files over dedicated transfer socket (`FileTransferService`); clipboard text/images pushed immediately. | Android NSD (mDNS) + UDP broadcast (`NetworkDiscovery`); auto-reconnects when PC IP changes. | TLS with paired cert/key validation; unpair closes active socket and purges peer identity. |
| **Syncthing** | Filesystem watcher with **`fsWatcherDelayS = 10s`** debounce + full rescan fallback (`rescanIntervalS = 3600s`). | Per-file **version vectors** (`(deviceID, counter)`); concurrent edits never lose data (deterministic `*.sync-conflict-YYYYMMDD-HHMMSS-<id>` file); `deleted = true` index tombstones kept indefinitely in index DB (or pruned only on reset). | Persistent index + out-of-sync queue; **block-level resume** (128 KiB–16 MiB variable blocks, SHA-256 per block) reuses partial temp `.syncthing.*.tmp` files across reconnects. | Unlimited file size; enforces `minDiskFree` (default 1%); Android wrapper supports Wi-Fi-only / charging / battery gates. | Local discovery UDP multicast/broadcast port `21027` + global discovery; BEP `Ping` every **90s** idle; exponential reconnect backoff. | Mutual TLS 1.3 with Device ID = SHA-256(cert); revoking device ID closes connection immediately. |
| **Join / Pushbullet** | Immediate push via FCM high-priority wake-up (<4 KiB payload) + direct LAN/HTTP fetch. | Append-only push/clip stream; server-assigned monotonic IDs; LWW for dismissals. | Cloud-backed queue (Pushbullet history; Join queues via Google Drive off-LAN); LAN direct path has no multi-day offline sync. | Pushbullet: **25 MiB** free / **1 GiB** Pro; Join: **unlimited on LAN**, Drive quota off-LAN; thumbnails sent inline, full file fetched on tap. | Join probes local Wi-Fi IP advertised via FCM/account; falls back to Drive when PC IP unreachable. | OAuth + optional user-passphrase E2EE (Join); revoking device invalidates OAuth/device token. |
| **Apple Universal Clipboard / Handoff** | Immediate **metadata-only** BLE Continuity advertisement on copy; **zero payload transferred** until paste. | Single-slot latest-copy LWW across iCloud devices; strict **~2 minute TTL** expires remote pasteboard item. | None (ephemeral by design); if device offline, paste simply uses local clipboard. | Metadata beacon only (~bytes); full payload fetched **lazily on demand** over AWDL (peer-to-peer Wi-Fi Direct) when user pastes. | BLE advertisement → peer-to-peer AWDL Wi-Fi Direct; immune to router IP changes, AP isolation, and VPNs. | Apple ID / iCloud Keychain rotated identity keys + encrypted BLE/AWDL session. |
| **Snapdrop / PairDrop** | Immediate push while browser tab is open; WebRTC DataChannel over LAN. | Stateless transfer; no sync store. | None; closing tab kills session; no mid-file resume across reloads. | Streams in **64 KiB chunks** via `File.slice()` with `bufferedAmount` / `bufferedamountlow` backpressure; RAM stays flat for multi-GB files. | WebSocket signaling server groups peers by public NAT IP or paired room ID; ICE candidates discover LAN IPs (mDNS host candidates). | WebRTC DTLS 1.2/1.3 (ephemeral certs) + WebSocket WSS signaling; paired rooms use secret tokens. |
| **Quick Share (Nearby Share)** | Sender-initiated push; Play Services wakes receiver automatically for `Your Devices` (same Google account). | Stateless transfer with transfer-ID dedupe. | Resumes interrupted multi-chunk payloads via offset acknowledgment during active session; no multi-day offline queue. | No hard file limit; receiver checks free storage before accepting; auto-accepts for own devices. | BLE fast discovery → upgrades to Wi-Fi Direct / LAN / hotspot; bypasses router AP isolation via Wi-Fi Direct. | Nearby Connections UKEY2 key exchange + authenticated account credentials; device visibility controls. |

---

### 2. Deep Dive by Topic (With Sources)

#### 2.1 When to Sync (Push vs Debounce vs Periodic, Bursts, Batching, Ordering)
- **Immediate metadata push vs debounced bursts:**
  - Live-link tools (**KDE Connect** [`core/backends/lan/lanlinkprovider.cpp`](https://invent.kde.org/network/kdeconnect-kde), **Sefirah** [`NetworkService.kt`](https://github.com/shrimqy/Sefirah-Android)) push single clipboard/text events immediately (<200 ms) over a persistent TCP/TLS socket.
  - Filesystem-level sync (**Syncthing**, [docs: File Versioning & Watching](https://docs.syncthing.net/users/config.html#config-option-folder.fswatcherduration)) deliberately coalesces rapid filesystem bursts with `fsWatcherDelayS = 10s` so 50 rapid saves produce one index batch instead of 50 round-trips and 50 `fsync` storms.
  - **Apple Universal Clipboard** ([Apple Platform Security — Continuity](https://support.apple.com/guide/security/welcome/web)) separates *announcement* (immediate, tiny metadata) from *payload transfer* (lazy on demand), eliminating wasted bandwidth and battery during rapid copy bursts.
- **Batching & Ordering:**
  - **Syncthing** ([BEP v1 Spec](https://docs.syncthing.net/specs/bep-v1.html)) batches `IndexUpdate` messages and sequences every folder entry with a monotonic `sequence` counter so pagination never skips or reorders entries.
  - **Snapdrop / PairDrop** ([PairDrop GitHub](https://github.com/schlagmichdoch/PairDrop)) streams 64 KiB chunks sequentially with `bufferedAmount` backpressure to prevent memory spikes during bursts.

#### 2.2 Change Tracking & Conflicts (Versions, Tombstones, Delete vs Edit Races, Renames, Clock Skew)
- **Clock skew & LWW hazards:** Wall-clock LWW breaks whenever PC and Android clocks diverge by even a few seconds (common during NTP drift or manual timezone/time changes). **Syncthing** avoids wall clocks entirely via Lamport/vector counters (`Vector{Counter{ID, Value}}`, [BEP v1 Spec](https://docs.syncthing.net/specs/bep-v1.html#conflict-handling)); **KDE Connect** uses timestamps only as a same-session echo-suppression guard, not for multi-day merge ([KDE Connect Clipboard Plugin](https://invent.kde.org/network/kdeconnect-kde/-/tree/master/plugins/clipboard)).
- **Deletes vs edits & never losing user data:** **Syncthing** records explicit `deleted = true` index entries (tombstones). When a remote edit races with a local edit or delete, Syncthing **never silently discards** a user's change: if versions are concurrent, it preserves both via deterministic conflict naming, and if a delete has a higher vector it wins cleanly.
- **Tombstone expiry:** Systems using monotonic revision cursors (like SQLite sync logs) must either retain tombstones for a bounded window (e.g., 30 days) and fall back to a **full snapshot** when a client's cursor predates the `floor` of pruned tombstones, or compact old tombstones into epoch resets.
- **Category renames:** Without a per-category `base_rev` (or `If-Match` / optimistic concurrency check), an offline phone replaying an old rename overwrites a newer PC rename unconditionally (classic lost-update anomaly).

#### 2.3 Offline Behavior (Queueing, Backoff, Caps/Expiry, Idempotency, Resume, Integrity)
- **Retry with exponential backoff + jitter:** Standard across **Syncthing** (reconnect loop doubling up to 60s), Android **WorkManager** (`BackoffPolicy.EXPONENTIAL`), and **KDE Connect** (re-broadcast on network change). Crucially, **permanent 4xx errors (`400`, `413`, `422`) must NEVER be retried as transient network errors**—otherwise a single bad item permanently head-of-line-blocks a FIFO queue.
- **Queue caps & TTL:** Offline queues need both an item/byte cap and an expiry TTL so a phone offline for weeks does not accumulate gigabytes of stale staged files or ambush the user with week-old Quick Sends on reconnect.
- **Idempotency / dedupe:** **Syncthing** deduplicates by content hash + path; REST sync engines use client-generated `Idempotency-Key` / `client_id` persisted across commits so a Wi-Fi drop *after* server commit and *before* `200 OK` reaches the phone does not duplicate the file.
- **Partial large-transfer resume & integrity:** **Syncthing** validates every block with SHA-256 and keeps `.syncthing.*.tmp` partial files for resume ([BEP Spec](https://docs.syncthing.net/specs/bep-v1.html)). **LocalSend** v2 lacks mid-file resume (tracked as a major feature request in [localsend/localsend#1194](https://github.com/localsend/localsend/issues/1194) and v3 protocol drafts). HTTP `Range` resume MUST verify an end-to-end **SHA-256** (not merely `bytes_received == Content-Length`) to catch silent file mutation or partial corruption across disconnects.

#### 2.4 Size Policy (Auto-Sync vs On-Demand, Thumbnails, Storage Pressure, Metered, Battery/Doze)
- **Metadata + thumbnail eager, full file lazy:** **Apple Universal Clipboard** fetches zero payload until paste. **Pushbullet / Join** push small text + preview thumbnails immediately and download attachments on tap. **Syncthing** syncs full files (because it is a folder replicator) and therefore must enforce `minDiskFree` (default 1%, [Syncthing FAQ](https://docs.syncthing.net/users/config.html#config-option-folder.mindiskfree)).
- **Android Doze & Background Limits:** On Android 12+, `WorkManager` periodic jobs have a **15-minute minimum interval**, are deferred arbitrarily during Doze (often 1–4+ hours when screen is off and unplugged), and expedited jobs are subject to daily quota buckets. Reliable sub-second LAN receive while backgrounded requires a **`connectedDevice` Foreground Service** (as used by **KDE Connect**, **Sefirah**, and Cloudwind's own `docs/research/BACKGROUND_DELIVERY.md`) with a persistent user-visible notification.

#### 2.5 Connectivity (Discovery, IP Change, Network Switch, VPN, Multi-NIC, AP Isolation, Firewall, Timeouts)
- **Discovery & IP change:** **LocalSend** (UDP multicast `224.0.0.167:53317`, [Protocol Spec](https://github.com/localsend/protocol)), **KDE Connect** (UDP broadcast `1716` + mDNS), **Sefirah** (Android `NsdManager` mDNS + UDP broadcast), and **Syncthing** (UDP `21027`) all avoid relying solely on a static QR-stored IP. When a router reassigns the PC's DHCP address, a single broadcast/mDNS announcement reconnects automatically within seconds without re-pairing.
- **Multiple NICs (Windows WSL / Hyper-V / Docker / VPN):** Windows machines routinely expose `172.16–31.x.x` (WSL/Hyper-V/Docker) and `10.x.x.x` (VPN) alongside `192.168.x.x` (real LAN). **LocalSend** repeatedly hits multi-NIC binding bugs ([localsend/localsend#1189](https://github.com/localsend/localsend/issues/1189)) and filters/prioritizes non-virtual interfaces or binds `0.0.0.0` while advertising filtered LAN candidates.
- **VPN & Android `Network` binding:** An active full-tunnel Android VPN hijacks default `Socket()` routing unless sockets are explicitly bound via `ConnectivityManager` to the Wi-Fi `Network.socketFactory` (with `NET_CAPABILITY_NOT_VPN` in `NetworkRequest`, per [Android `NetworkRequest.Builder` docs](https://developer.android.com/reference/android/net/NetworkRequest.Builder)).
- **Windows Firewall & AP Isolation:** Windows Defender Firewall silently drops inbound TCP on **Public** Wi-Fi profiles (a top support issue for LocalSend, e.g., [localsend/localsend#198](https://github.com/localsend/localsend/issues/198), and KDE Connect Windows). Hotel/guest **AP isolation** blocks client-to-client LAN frames completely; well-behaved LAN tools explicitly diagnose and surface "PC unreachable — check Wi-Fi profile (Private vs Public), firewall, VPN, or AP isolation" instead of spinning silently.
- **Keepalives & Timeouts:** **KDE Connect** uses TCP keepalive (`30s` idle) and **Syncthing** sends application-level `Ping` at `90s` idle so dead half-open NAT/Wi-Fi sockets are detected in <1 min rather than hanging for OS defaults (2 hours on Windows).

#### 2.6 Security Baseline Affecting Reliability (TLS Pinning, Token Rotation, Revoked Devices)
- **Self-signed cert pinning** (**LocalSend**, **KDE Connect**, **Syncthing**) eliminates CA expiration issues on offline LANs, provided the cert lifetime is long (10+ years) and pin mismatch surfaces a clear "PC identity changed — re-pair" error rather than infinite silent retries.
- **Revocation / Unpair:** **KDE Connect** and **Syncthing** immediately sever live connections and purge peer queues/state on unpair so revoked devices cannot linger on open long-polls or leak queued items to a later-paired device.

---

## Part B — Audit of Cloudwind Against Part A

### 1. Current Architecture Map

Cloudwind runs **one pinned-TLS HTTPS/1.1 server** on the PC (`0.0.0.0:47615`, max 32 concurrent threads, `lan_http.rs:14-18, 92-109`) serving three distinct LAN planes:

1. **Phone → PC Quick Send:** `POST /lan/v1/plan` + `PUT /lan/v1/file/<sha>?delivery=quick` (`lan.rs:584-627`), staged on Android in `filesDir/send_queue/` (`SendQueue.kt:175-285`), delivered by `SendWorker` (`SendQueue.kt:503-573`).
2. **PC → Phone Quick Send (Outbox):** `GET /lan/v1/outbox`, `GET /lan/v1/outbox/events?wait=60`, `GET /lan/v1/outbox/<id>/file` (`Range`), `POST /lan/v1/outbox/<id>/ack` (`outbox.rs`, `lan.rs:672-730`), received by `OutboxReceiver` (`OutboxReceiver.kt`), driven by foreground loop (`MainViewModel.kt:238-252`), opt-in `InstantReceiveService` (`InstantReceiveService.kt`), and 15-min `OutboxWorker` (`OutboxReceiver.kt:405-472`).
3. **Two-Way Shared Categories (Shelf Mirror):** `GET /lan/v1/shelf/changes?since=<epoch.rev>&wait=25`, `POST /lan/v1/shelf/items` (JSON text or binary file), `/update`, `/delete`, `/categories`, `/file` (`Range`), `/thumb` (`shelf_sync.rs`, `sqlite/sync.rs`), synced by `ShelfSyncManager` (`ShelfSyncManager.kt`) + `ShelfDb` + `ShelfOpReplayer` (`ShelfMirrorLogic.kt`), driven by foreground long-poll (`MainViewModel.kt:255-273`), foreground `replayNudge` (`MainViewModel.kt:276-286`), and `OutboxWorker` (`OutboxReceiver.kt:466-468`).

---

### 2. Topic-by-Topic Audit

#### 2.1 When to Sync (Push vs Debounce vs Periodic, Bursts, Batching, Ordering)

| Aspect | Current Behaviour (`file:line`) | Correct? | Gap |
|---|---|---|---|
| **PC → Phone shared-category push** | Foreground app holds `GET /lan/v1/shelf/changes?wait=25` (`MainViewModel.kt:261`, `shelf_sync.rs:413-436`), waking immediately via `Condvar` on `ShelfEvent` (`shelf_sync.rs:172-200`). When app is closed, **only** `OutboxWorker` (15-min periodic, `OutboxReceiver.kt:415, 467`) pulls it. **`InstantReceiveService` (`InstantReceiveService.kt:103-114`) ONLY watches `/lan/v1/outbox/events` and NEVER syncs shared categories.** | **Partial** | With app closed + Instant Receive ON, PC→phone Quick Send arrives in <1s, but PC→phone shared-category adds wait 15+ min (or hours in Doze). |
| **Phone → PC shared-category push** | In-app edits send `replayNudge` (`MainViewModel.kt:277, 456`) for immediate replay. Share-sheet "Add to category" (`SendToPcActivity.kt:250-282`) calls `OutboxScheduler.checkSoon(ctx)` (`OutboxReceiver.kt:420-429`). | **Broken off-Wi-Fi** | `OutboxScheduler.checkSoon` has `NetworkType.NOT_REQUIRED` (`OutboxReceiver.kt:410`) and `ExistingWorkPolicy.KEEP` (`OutboxReceiver.kt:422`). Sharing off-Wi-Fi runs `OutboxWorker` immediately, skips `ShelfSyncManager` (`Device.onLocalNetwork == false`), and returns `Result.success()` (`OutboxReceiver.kt:466-470`)! Returning home to Wi-Fi waits up to 15+ min (unlike `SendScheduler`, which uses Wi-Fi `NetworkRequest` constraints at `SendQueue.kt:507-515`). |
| **Burst handling & fsync batching** | `Outbox::enqueue` (`outbox.rs:344-403`) rewrites + `fsync`s `queue.json` per call; `OutboxStore` (`OutboxReceiver.kt:85-160`) rewrites `received.tsv` + `delivered.tsv` per item. `ShelfOpReplayer` (`ShelfMirrorLogic.kt:296-393`) replays ops 1-by-1 synchronously with zero local compaction (offline add+delete still uploads then deletes). `OutboxWorker` (`OutboxReceiver.kt:446`) fetches at most `LIST_LIMIT = 100` (`outbox.rs:21`) per 15-min tick without looping. | **Weak** | 50 rapid adds cause 50+ full JSON/TSV rewrites + 50 sequential HTTP requests; >100 outbox items stall for 15 min per 100-item batch. |
| **Ordering guarantees** | `sqlite/sync.rs:140-151, 594-662`: single SQLite mutex + global monotonic `sync_state.rev` ensures categories always precede items across pages (`limit = 100`, `shelf_sync.rs:31`). Outbox lists oldest-first (`outbox.rs:559`). | **Good** | Strong design on Shelf deltas. Only gap: `MainActivity.kt:200-206` runs `vm.refresh()` every **4 seconds** unconditionally while resumed, re-reading the entire `ShelfDb` mirror + stat'ing all thumbnails even when idle. |
| **Manual "Sync Clips Now"** | `MainViewModel.kt:296-305` calls `shelfSync.syncOnce(waitSecs = 0)` while foreground `syncWhileVisible` holds `ShelfSyncManager.syncLock` for up to 25s (`ShelfSyncManager.kt:69, 108`). | **Broken** | `syncLock.tryLock()` returns `false` → `Outcome.Busy`, silently doing nothing while UI toasts `"Syncing with PC…"`. |

#### 2.2 Change Tracking & Conflicts

| Aspect | Current Behaviour (`file:line`) | Correct? | Gap |
|---|---|---|---|
| **Monotonic revisions & tombstones** | `sqlite/sync.rs:43, 58-152, 409-422`: `sync_state.rev` + `epoch` + `sync_tombstones` (`TOMBSTONE_RETENTION_MS = 30d`). Pruned tombstones bump `floor`; stale cursors automatically get `full: true` snapshot. | **Good** | Clean, clock-skew-immune cursor design. |
| **Delete vs edit / category race (Phone → PC)** | `ShelfMirrorLogic.kt:374-385`: if phone queued an item offline for category `C`, and PC deleted or made `C` private before reconnect, PC returns `404`/`403`, and `ShelfOpReplayer` **immediately deletes the staged file and drops the op silently** (`cleanupStagedFile`, `removePendingOp`). | **P0 Data Loss** | User's offline-captured photo/file/note vanishes forever with zero warning, notification, or recovery category. |
| **Promoted Quick Send delete** | Moving a Quick Send drop into a category calls `promote_quick_send` (`shelf_api.rs:276-282`) → `drops.promote` (`drops.rs:358`, `mode = DropMode::Save`). Deleting that item (`shelf_sync.rs:808` / `shelf_api.rs:333`) calls `drops.delete_quick(&drop_id)` which `bail!`s (`drops.rs:385-387`: `"only temporary Quick Send files can be deleted from Cloudwind"`). | **P0 Crash/Jam** | Returns `HTTP 500 {"error":"internal"}` (empirically reproduced via `audit_deleting_promoted_quick_send_in_shared_category_returns_204`), which permanently jams Android's `ShelfOpReplayer` FIFO queue! |
| **Concurrent category rename** | `ShelfSyncManager.kt:94-108` replays pending ops **before** pulling PC changes. `POST /lan/v1/shelf/categories/{id}/update` (`shelf_sync.rs:856-880`, `sqlite/sync.rs:473-507`) has no `base_rev` or `updated_ms` check. | **Flawed** | A 3-day-old offline phone rename unconditionally overwrites a rename made on PC 5 minutes ago (blind replay-wins). |
| **Clock skew** | Shelf cursor uses integer `rev` (immune to skew). `Outbox` uses PC-only `now_secs()` for 7-day TTL (`outbox.rs:18, 496`). `ShelfDb` `createdAt` uses device wall clock for optimistic overlay ordering (`ShelfMirrorLogic.kt:139-227`). | **Mostly Good** | Minor display sort glitch if phone clock is far ahead/behind PC until server response replaces optimistic timestamp. |

#### 2.3 Offline Behavior (Queueing, Backoff, Caps/Expiry, Idempotency, Resume, Integrity)

| Aspect | Current Behaviour (`file:line`) | Correct? | Gap |
|---|---|---|---|
| **FIFO head-of-line jam on permanent errors** | `ShelfSync.kt:343, 386, 412, 424, 449, 475, 487` throws generic `IOException("PC replied HTTP 413/400/500")`; `ShelfSync.kt:448` maps `403` on `createShelfCategory` to `throwAuthError` → `LanUnavailable`. `ShelfMirrorLogic.kt:388-392` treats `IOException` & `LanUnavailable` as transient network errors (`stoppedByNetwork = true`) and **never advances past `ops.first()`**. | **P0 Queue Jam** | A single oversized (>50 MiB) shared file, bad request, or `500` permanently bricks ALL subsequent shared-category sync from phone to PC forever, invalidating `LanSession` on every poll (`ShelfSyncManager.kt:100-103`) and showing zero error. |
| **Quick Send Phone→PC idempotency** | `lan.rs:312-318, 456`: Direct Quick Send passes `cloud_id: None` to `drops.place_at` and deletes `.part` upon placement. `SendQueue.kt:483-492` retries on `IOException` by querying `plan` (gets `offset = 0`) and re-uploading. | **P0 Duplicate** | If Wi-Fi drops after PC commits `drops.place` and before `200 OK` arrives at phone, Android re-uploads the entire file from byte 0, creating `file (1).ext` and a second Shelf item / auto-reveal. |
| **Queue caps & TTL** | `outbox.rs:18`: 7-day TTL, **no item count or byte cap**. `SendQueue.kt`: **no item cap, no byte cap, no TTL**. `ShelfDb` `pending_ops`: **no item cap, no byte cap, no TTL**. | **P1/P0 Risk** | Unbounded disk growth on both PC (`state/outbox/`) and Android (`filesDir/send_queue/`, `filesDir/shelf_queue/`). Week-old `SendQueue` items ambush user on reconnect. |
| **Partial large-transfer resume** | Phone→PC Quick Send: resumable via `.part` + `plan` offset (`lan.rs:348-441`, `SendQueue.kt:446-492`). PC→Phone Outbox & Shelf file fetch: resumable via HTTP `Range` (`outbox.rs:595-609`, `OutboxReceiver.kt:361-362`, `ShelfCache.kt:100-127`). **Phone→PC `AddFileItem` (`shelf_sync.rs:695-772`, `ShelfSync.kt:405-417`): NO resume** (restarts 0→64 MiB from byte 0 on any Wi-Fi hiccup). | **Partial** | 50–64 MiB shared-category uploads from phone restart from scratch on any drop. |
| **Integrity hashes (SHA-256)** | Phone→PC Quick Send: verified end-to-end (`lan.rs:442-446`). Phone→PC Shelf upload: PC computes SHA-256 while streaming (`sqlite/sync.rs:345-397`), **phone does not send expected SHA-256** (silent truncation caught only by `Content-Length`). **PC→Phone Outbox (`outbox.rs:47-55`, `OutboxReceiver.kt:368`) and `ShelfCache.fetchFullFile` (`ShelfCache.kt:129-136`): ZERO SHA-256 verification** (`ShelfCache` does not even check `res.total == expectedSize`!). | **P0 Integrity** | Resumed Outbox/Shelf downloads can silently publish corrupted or mutated files (especially if a PC `FileMode::Reference` file changes between Range chunks!). |
| **Outbox multi-phone & unpair isolation** | `outbox.rs:17`: single hardcoded `PHONE_ID = "cloudwind-phone"` shared by all paired phones (`paired_devices.rs`). `web.rs:975-979`: unpairing last phone calls `outbox.clear_phone_seen()` but **does NOT clear pending items** or wake `outbox.ready`. Android `unpair()` (`MainViewModel.kt:681-701`) and `RevocationHandler.handleRevoked()` (`RevocationHandler.kt:20-34`) **do NOT clear `SendQueue`** (`filesDir/send_queue/`). | **P0 Data Leak** | (1) With 2 paired phones, Phone A acking an outbox item deletes it for Phone B. (2) Unpairing Phone A and pairing Phone B delivers Phone A's queued outbox items to Phone B. (3) Unpairing PC A and pairing PC B uploads PC A's queued `SendQueue` files to PC B! |

#### 2.4 Size Policy, Memory & Storage Pressure

| Aspect | Current Behaviour (`file:line`) | Correct? | Gap |
|---|---|---|---|
| **PC→Phone auto-sync vs lazy fetch** | Shared categories sync metadata + inline text ≤64 KiB (`shelf_sync.rs:34`) eagerly; thumbnails (lazy on scroll, 32 MiB LRU, `ShelfCache.kt:22`) and full files (lazy on tap, 64 MiB LRU, `ShelfCache.kt:23`) are on-demand. Outbox downloads files **eagerly** up to unlimited size (`OutboxReceiver.kt:341-380`). | **Good for Shelf, Risky for Outbox** | Outbox auto-downloads multi-GB files eagerly over Wi-Fi without asking the phone user. |
| **Phone→PC Add-to-Category size gate** | PC enforces 50 MiB files / 64 MiB images / 1 MiB text (`shelf_sync.rs:33, 717-724`). **Android `stageUriForShelf` (`SendToPcActivity.kt:172-194`) has ZERO size check and ZERO `StatFs` free-space check.** | **P0 Queue Jam + Storage** | Sharing a 2 GB video via "Add to category" copies all 2 GB into internal `filesDir/shelf_queue/`, then gets `413` from PC, then **jams the queue forever** while leaving 2 GB stranded on disk! |
| **PC `lan_http` body drain on `413`** | `lan.rs:643` calls `req.trust()` after auth. When `shelf_sync.rs:722` returns `413 too_large` without reading the body, `lan_http.rs:138-144` skips `(!trusted && left > DRAIN_LIMIT)` and calls `drain(&mut conn, left)` for **the entire `Content-Length` (e.g., 2 GB)**! | **P0 Resource DoS** | Empirically reproduced (`audit_trusted_413_closes_connection_instead_of_draining_oversized_body`): server pins a `lan-conn` thread for up to `IO = 120s` (or drains gigabytes) after returning `413`. |
| **PC Outbox synchronous file copy** | `outbox.rs:344-403` copies outgoing files into `state/outbox/<id>.data` synchronously on the caller's thread — which is the **single-threaded `web::serve` HTTP thread** (`web.rs:1045-1056`)! | **P0/P1 Freeze** | Sending a 2 GB file freezes the entire PC dashboard/tray API for 5–20s and doubles disk usage with no disk-space check. |
| **PC Clipboard capture RAM spike** | `capture.rs:696-700`: `read_bounded_file` allocates a `Vec<u8>` up to **50 MiB in RAM** to hash and write copied files, directly violating Priority #1 (runtime memory). Also `sqlite/mod.rs:416` names `.part` temp files with whole-second `now_secs()` (`<clean>.<secs>.part`), risking filename collision in same-second bursts. | **P1 RAM / Race** | 50 MiB heap spike per file capture; same-second duplicate filenames can clobber each other's `.part` file. |
| **Android `ShelfCache.fetchFullFile` storage safety** | `ShelfCache.kt:80-142` never checks `StatFs` free bytes (unlike `OutboxReceiver.ensureSpace` with 64 MiB reserve at `OutboxReceiver.kt:385-387`), has no max file cap, and `pruneDir(..., 64 MiB, keep = dst)` keeps a 2 GB fetched file permanently in cache. | **P0/P1 Storage** | Fetching a large PC-referenced file can exhaust Android internal storage and trigger `SQLITE_FULL`. |
| **Android battery / Doze / Metered** | `InstantReceiveService` uses `connectedDevice` FGS + `PARTIAL_WAKE_LOCK` only briefly during active download (`InstantReceiveService.kt:61, 148-157`), which is battery-friendly. `Device.onLocalNetwork` (`Device.kt:23-32`) allows Wi-Fi or Ethernet (unmetered check not enforced on hotspot Wi-Fi, which is fine for LAN). | **Good** | Well-engineered power profile for Outbox; just needs to cover shared-category wake-ups too. |

#### 2.5 Connectivity (Discovery, IP Change, Multi-NIC, VPN, AP Isolation, Firewall, Timeouts, UX)

| Aspect | Current Behaviour (`file:line`) | Correct? | Gap |
|---|---|---|---|
| **Discovery & PC IP change** | **Zero local discovery** (no mDNS/NSD, no UDP broadcast). `LanSession.kt:93-96` probes only `settings.lastLanHost` + static `pairing.lanAddrs` captured at QR scan time (cloud `lan_hint` is unused in LAN-only mode). | **P1 Disconnect** | When the router reassigns the PC's DHCP IP (router reboot, lease expiry, phone hotspot), the phone **permanently disconnects** until the user re-pairs via QR! |
| **Multi-NIC ordering on Windows** | `lib.rs:289-299` `local_addrs()` collects *every* non-loopback RFC1918 IPv4 address (`if_addrs`) with no filtering of WSL/Hyper-V/Docker/VPN adapters and no sorting. `LanSession.kt:97-104` probes them **sequentially** with `1500 ms` connect timeout (`LanHttp.kt:23`) each. | **P1 Latency** | 4 virtual interfaces ahead of the real Wi-Fi IP add **6 seconds of black-hole delay** on every reconnect (`LanSession.obtain` is `@Synchronized`, stalling all UI/sync callers!). |
| **VPN handling** | `InstantReceiveService.kt:129` binds sockets to the Wi-Fi `Network` via `network.socketFactory` (bypasses Android VPN). **`LanSession.obtain()` (`LanSession.kt:72, 98`) uses `cm.activeNetwork` + unbound `Socket()`!** | **P1 Broken on VPN** | With a full-tunnel Android VPN active, `Device.onLocalNetwork(ctx)` returns `false` (active network is `TRANSPORT_VPN`), completely breaking Quick Send Phone→PC, Shelf Sync, and `ShelfCache` even while `InstantReceiveService` stays connected! |
| **Windows Firewall & AP Isolation** | `install.rs` adds zero Windows Firewall rules; relies on first-run OS prompt. No client-side distinction between "PC off", "Windows Firewall / Public network profile blocking TCP 47615", and "AP isolation". | **P1 UX** | Users on Windows Public Wi-Fi silently see `"PC not on Wi-Fi"` with no actionable remediation. |
| **Timeouts & Keepalives** | `lan_http.rs:14-18`: `IDLE = 35s`, `IO = 120s`, `MAX_CONN = 32`. `LanHttp.kt:23-24`: `CONNECT_MS = 1500`, `READ_MS = 25000`, `IDLE_CLOSE_MS = 28000`. `InstantReceiveService.kt:96`: `EVENT_WAIT_SECS = 60` (read timeout `75s`). **Neither PC nor Android sets TCP keepalive (`SO_KEEPALIVE`)** on long-poll sockets. | **P1 Half-open hangs** | On silent Wi-Fi drop without TCP RST, `InstantReceiveService` hangs for up to **75s** and PC `lan-conn` threads sit occupied until `60s` long-poll timeout (`shelf_sync` `25s`, `outbox` `60s`, `upload` `120s`). |
| **Failure surfacing** | `ShelfSyncManager.kt:79-115` swallows replay drops (`ShelfCategoryPrivate`/`NotFound`), `413`/`500` jams, and `Busy` outcomes without UI banner/toast/badge. `SendToPcActivity.kt:284` toasts `"Added to <cat>"` immediately on local staging even if upload later fails permanently. `MainViewModel.kt:296-305` toasts `"Syncing with PC…"` even when `syncOnce` immediately returns `Busy`. | **P1 Silent Failure** | Users believe items synced when they were dropped, jammed, or skipped. |

#### 2.6 Security Baseline Affecting Reliability

| Aspect | Current Behaviour (`file:line`) | Correct? | Gap |
|---|---|---|---|
| **TLS pinning & cert lifetime** | Self-signed cert in `state/lan-cert.pem` pinned by SHA-256 fingerprint (`lan.rs:139-192`, `LanHttp.kt:241-265`). Pin mismatch throws `LanUnavailable` (`LanHttp.kt:69-72`)—indistinguishable from offline PC! | **P1 UX** | If user resets PC state (regenerating cert), Android silently retries forever as "PC offline" instead of showing "PC certificate changed — please re-pair". |
| **Revocation mid-transfer** | Per-phone tokens checked per HTTP request (`lan.rs:633-642`). `unpair` (`web.rs:970-983`) revokes token in `paired_devices.rs`, **does NOT wake parked `outbox/events` (up to 60s) or `shelf/changes` (up to 25s) long-polls**, and **never rechecks auth mid-upload (`lan.rs:423-435`) or mid-download (`outbox.rs:610-635`)**. | **P1 Delayed Revoke** | A revoked phone finishes an in-flight 2 GB download/upload uninterrupted and holds a long-poll slot for up to 60s before noticing `401 revoked`. |
| **Windows `inbox::random_id()` entropy** | `inbox.rs:50-60` opens `/dev/urandom` (fails on every call on Windows) and falls back to `SystemTime::now().as_nanos()` with no atomic counter or `OsRng`. | **P1/P2** | `outbox.rs:14` already uses `rand::rngs::OsRng`; `inbox.rs` still risks `DropItem.id` collision under concurrent multi-threaded Quick Sends on Windows and wastes a syscall per call. |

---

### 3. Concrete Scenario Walkthrough

| Scenario | Exact Current Behaviour | Verdict |
|---|---|---|
| **1. Add item to shared category on PC → when does phone learn?** | • **App open:** Wakes `GET /lan/v1/shelf/changes?wait=25` via `Condvar` (`shelf_sync.rs:195`), appears in **<200 ms**.<br>• **App closed + Instant Receive ON:** `InstantReceiveService` (`InstantReceiveService.kt:103`) ONLY listens to `/lan/v1/outbox/events`, so shared categories **do NOT wake**! Phone waits for 15-min `OutboxWorker` (`OutboxReceiver.kt:467`) — **15 min to hours (Doze)**.<br>• **App closed + Instant Receive OFF:** 15-min `OutboxWorker` (or hours in Doze); immediately on next app open. | **Gap (P1):** Instant Receive should also wake on Shelf changes (or multiplex a single `/lan/v1/events` stream). |
| **2. Add item to shared category on Phone → when does PC learn?** | • **In-app on Wi-Fi:** `replayNudge` (`MainViewModel.kt:277`) pushes immediately (**<300 ms**).<br>• **Share sheet on Wi-Fi:** `OutboxScheduler.checkSoon` (`SendToPcActivity.kt:280`) runs expedited `OutboxWorker` (**1–3 s**), unless `OutboxWorker` is already running (`ExistingWorkPolicy.KEEP` drops the trigger → waits up to 15 min!).<br>• **Off Wi-Fi → arrive home:** `checkSoon` runs immediately off-Wi-Fi, skips sync, returns `Result.success()` (`OutboxReceiver.kt:470`); waits up to **15+ min** on Wi-Fi arrival! | **Gap (P1):** Add Wi-Fi-constrained WorkManager trigger + `APPEND_OR_REPLACE` for pending Shelf ops. |
| **3. Add 50 items in 5 seconds** | • **PC → Phone (Shelf):** SQLite triggers record 50 revisions cleanly; phone fetches all 50 in **1 page** (`limit = 100`, `shelf_sync.rs:31`) — **fast & clean**.<br>• **PC → Phone (Outbox):** 50 full `queue.json` rewrites + `fsync`s on PC (`outbox.rs:402`); 50 sequential downloads + 100 TSV rewrites on Android (`OutboxReceiver.kt`). If >100 items, `OutboxWorker` stops at 100 and waits 15 min.<br>• **Phone → PC (Shelf):** 50 sequential HTTP POSTs via `ShelfOpReplayer` (no batching); `write_owned_file` (`sqlite/mod.rs:416`) can collide `.part` filenames if two identical filenames arrive in the same second.<br>• **Phone → PC (Quick Send):** 2 parallel streams (`SendQueue.kt:499`); clean except concurrent `inbox::random_id()` collision risk on Windows. | **Gap (P1):** Batch outbox/Shelf ops, fix `.part` uniqueness & `OutboxWorker` drain loop. |
| **4. 2 GB file** | • **PC clipboard/category:** Stored as `FileMode::Reference` (>50 MiB, `capture.rs:513-525`), metadata syncs fine. If phone taps to open (`ShelfCache.fetchFullFile`), Android downloads 2 GB with **no free-space check, no size cap, no SHA-256 check**, and **never evicts it** from the 64 MiB cache (`keep = dst`, `ShelfCache.kt:134`).<br>• **PC → Phone Quick Send:** `outbox.rs` copies 2 GB synchronously on single-threaded `web::serve` (freezes PC UI, doubles disk), Android eagerly downloads 2 GB over Wi-Fi (checks `freeBytes >= 2 GB + 64 MiB`, no SHA-256).<br>• **Phone → PC Quick Send:** Stages 2 GB to `filesDir/send_queue/`, streams with `.part` resume + SHA-256 (**works**, though no pre-staging `StatFs` check on Android).<br>• **Phone → PC Add to category:** Copies all 2 GB to `filesDir/shelf_queue/` (`SendToPcActivity.kt:172`), PC returns `413 too_large` (`shelf_sync.rs:722`), PC `lan_http.rs:140` **drains 2 GB** on the server thread, Android catches `IOException` and **permanently jams the entire Shelf pending-ops queue forever**! | **Severe (P0):** Multiple P0 bugs triggered by one 2 GB file. |
| **5. Phone offline for 1 week** | • **PC Outbox:** Items expire after `TTL = 7 days` (`outbox.rs:18`); silently purged on PC.<br>• **Shared categories:** Tombstones kept for **30 days** (`sqlite/sync.rs:43`), so 1-week delta sync succeeds cleanly; >30 days falls back cleanly to `full: true` snapshot.<br>• **Phone `SendQueue` & `pending_ops`:** Never expire; stay on disk forever. Upon reconnect, `SendQueue` uploads week-old files (no warning), and `pending_ops` replays stale renames/edits **before** pulling PC changes (overwriting newer PC edits) or silently deletes items whose category was deleted/privatized during the week! | **Gap (P0/P1):** Silent data loss on gone category; stale rename clobber; no TTL/stale prompt on `SendQueue`. |
| **6. Both sides delete / edit / rename same category** | • **Phone edits item / adds item while PC deletes or privatizes category:** PC returns `404`/`403`; Android **silently deletes staged file and drops op** (`ShelfMirrorLogic.kt:374-385`) → **data loss**.<br>• **Both rename same category:** Android replays its queued rename *first* (`ShelfSyncManager.kt:94`), blindly overwriting PC's newer rename (`sqlite/sync.rs:473`).<br>• **Phone deletes promoted Quick Send item in shared category:** PC returns **`500 internal`** → **permanent FIFO queue jam**! | **Severe (P0):** Data loss + queue jam + lost rename. |
| **7. PC's IP changes** | `LanSession.kt:93-96` tries only `lastLanHost` + stale QR `lanAddrs`. With no mDNS/UDP discovery (and no cloud hint in LAN-only mode), **phone stays permanently offline until re-paired**. | **Gap (P1):** Add LAN mDNS / UDP discovery verified by pinned TLS fingerprint. |
| **8. Phone unpaired mid-transfer** | • **In-flight Quick Send upload/download:** Continues to completion (`lan.rs:423`, `outbox.rs:610` never recheck `paired_devices`).<br>• **Parked long-poll:** Holds PC thread for up to **60s** (`outbox/events`) or **25s** (`shelf/changes`) because `web.rs:975` doesn't notify waiters.<br>• **Leftover queues:** PC keeps pending outbox items for the *next* paired phone (`web.rs:975`); Android keeps `filesDir/send_queue/` for the *next* paired PC (`MainViewModel.kt:681`, `RevocationHandler.kt:20`). | **Severe (P0/P1):** Cross-device data leak + delayed revocation. |
| **9. Are failures shown to the user?** | Mostly **no**: `ShelfOpReplayer` drops & jams are completely silent; `SendToPcActivity` toasts success before upload; `syncShelfNow()` toasts `"Syncing…"` on `Busy`; cert-pin mismatch looks like "PC offline"; Windows Public Firewall block looks like "PC not on Wi-Fi". | **Gap (P1):** Surface failed/quarantined ops, pin mismatch, and reachability diagnostics. |
| **10. Can items duplicate or vanish?** | **Duplicate:** (a) Phone→PC Quick Send Wi-Fi drop after PC `drops.place` commit before `200 OK` (`lan.rs:456`, `SendQueue.kt:483`); (b) Concurrent same-timestamp `inbox::random_id()` on Windows (`inbox.rs:50`) overwrites instead of duplicating.<br>**Vanish:** (a) Offline phone item added to a category later deleted/privatized on PC (`ShelfMirrorLogic.kt:374-385`); (b) Multi-phone Outbox where Phone A acks Phone B's item (`outbox.rs:17`); (c) PC Outbox item silently expiring at 7d while phone was away. | **Confirmed (P0):** Both duplication and silent vanishing exist today. |

---

### 4. Empirical Verification Results

All baseline tests were executed on this worktree (`251cca5`):
- `cargo test -p cloudwind-shelf-core --features sqlite`: **94 passed, 0 failed**.
- `cargo test -p cloudwind-agent --features shelf`: **78 passed, 0 failed, 1 ignored** (existing live-clipboard test).
- `android/gradlew.bat :core:test :app:testDebugUnitTest`: **BUILD SUCCESSFUL** (all tests passed).

Three ignored failing regression tests were added (without modifying product code) to prove the highest-severity P0 defects:
1. [`crates/cloudwind-agent/src/shelf_sync_tests.rs`](file:///C:/Users/watrm/.t3/worktrees/cloudwind/t3-103e24af-0d8c9731489c10c4/crates/cloudwind-agent/src/shelf_sync_tests.rs#L500-L545) — `audit_deleting_promoted_quick_send_in_shared_category_returns_204`:
   - Verified with `cargo test -p cloudwind-agent --features shelf -- --ignored audit_`: **FAILED** (`left: 500, right: 204`), confirming `AgentShelfApi::delete` → `drops.delete_quick` fails with HTTP 500 on any Quick Send item moved into a shared category.
2. [`crates/cloudwind-agent/src/shelf_sync_tests.rs`](file:///C:/Users/watrm/.t3/worktrees/cloudwind/t3-103e24af-0d8c9731489c10c4/crates/cloudwind-agent/src/shelf_sync_tests.rs#L547-L603) — `audit_trusted_413_closes_connection_instead_of_draining_oversized_body`:
   - Verified with `cargo test -p cloudwind-agent --features shelf -- --ignored audit_`: **FAILED** (`Os { code: 10060, kind: TimedOut }`), confirming `lan_http.rs:140` keeps the connection open and blocks in `drain()` after replying `HTTP/1.1 413` to an authenticated oversized upload.
3. [`android/app/src/test/kotlin/dev/cloudwind/app/ShelfMirrorLogicTest.kt`](file:///C:/Users/watrm/.t3/worktrees/cloudwind/t3-103e24af-0d8c9731489c10c4/android/app/src/test/kotlin/dev/cloudwind/app/ShelfMirrorLogicTest.kt#L236-L287) — `audit_http_413_too_large_does_not_permanently_jam_subsequent_pending_ops`:
   - Compiled and verified with `:app:testDebugUnitTest`; demonstrates `ShelfOpReplayer.replayAll` returns `applied = 0, remaining = 2, stoppedByNetwork = true` on `IOException("PC replied HTTP 413")`, permanently blocking subsequent valid ops.

*(Note: we also empirically tested `inbox::random_id()` in a 1000-call single-threaded loop on Windows 11 and observed 0 collisions because `File::open("/dev/urandom")` takes ~10 µs and Windows 11's `GetSystemTimePreciseAsFileTime` has 100 ns resolution; therefore it was downgraded from P0 to P2 concurrency/entropy cleanup rather than overstated.)*

---

## Part C — Recommendations

### 1. Proposed Sync Policy (Concrete Numbers & Rationale)

Priorities honored: **1. runtime memory, 2. speed, 3. binary size**.

| Policy Parameter | Recommended Value | Peer Evidence | RAM / Battery / Speed Cost |
|---|---|---|---|
| **Push latency & burst debounce** | **150 ms** trailing coalesce (max **1.0 s** wait) on PC `ShelfSync` / `Outbox` notifications and Android `replayNudge`; single multiplexed `/lan/v1/events` stream for `InstantReceiveService` covering **both** Outbox and Shelf revision bumps. | KDE Connect/Sefirah immediate push (<200 ms) + Syncthing debounce concept tuned for interactive clipboard bursts (150 ms collapses 50-item pastes into 1 wake-up without perceptible lag). | **RAM:** ~0 extra (1 `Condvar` + 1 connection instead of 2). **Battery:** eliminates redundant wake-ups & TLS handshakes. **Speed:** <200 ms interactive; 50-item burst in 1 batch. |
| **Delta & queue batch sizes** | Shelf `/changes` page: **100 entries** (keep). Outbox drain loop: up to **100/page**, looping up to **500/run** (with `shouldStop` check). Outbox `queue.json` & Android `OutboxStore` writes: coalesce per batch (1 `fsync` per batch, not per item). | Syncthing BEP batched index updates. | **RAM:** <512 KiB per page. **Speed:** 10–50× faster on 50-item bursts. |
| **Retry & backoff schedule** | Transient network/5xx errors: **1s → 3s → 10s → 30s → 60s** (+20% jitter) in foreground/FGS; WorkManager **30s exponential** (cap 15m) with Wi-Fi/Ethernet `NetworkRequest` constraint (no `INTERNET` capability required). **Permanent 4xx (`400`, `413`, `422`)**: **0 retries** — quarantine op immediately and surface error banner. | Syncthing 60s cap; Android WorkManager best practice; eliminates infinite retry battery drain. | **Battery:** massive win (stops retrying dead 413s). **RAM:** 0. |
| **Queue caps & TTL** | • **PC Outbox:** max **200 items** or **2 GiB** total on disk (per paired device), **7-day TTL**.<br>• **Android `SendQueue`:** max **100 items** or **2 GiB** staged, **7-day TTL** (confirm before sending items >24h old, or auto-expire at 7d).<br>• **Android `pending_ops` (`shelf_queue/`):** max **500 ops** or **512 MiB** staged, **14-day TTL**; compact redundant local ops before replay (e.g., offline create+delete → drop both). | Syncthing `minDiskFree`; Pushbullet/Join bounded queues; prevents disk exhaustion & stale-send surprises. | **RAM:** negligible. **Storage:** bounded predictably; prevents `SQLITE_FULL`. |
| **Per-item size policy** | • **Shared categories (auto-sync):** metadata + text ≤ **64 KiB** inline; thumbnails ≤ **128 KiB** lazy on scroll (32 MiB LRU). Phone→PC upload cap: **50 MiB** files / **64 MiB** images / **1 MiB** text — **checked on Android BEFORE staging**! Above 50 MiB: prompt user *"Too large for category — Quick Send to PC instead?"* (one-tap handoff to resumable Quick Send).<br>• **PC→Phone on-demand fetch (`ShelfCache`):** stream with `Range` + **SHA-256 verification** + `StatFs` check (`free >= size + 128 MiB`); files > **64 MiB** save directly to Downloads/MediaStore instead of permanently pinning the 64 MiB app cache.<br>• **Quick Send (PC↔Phone):** **no hard size cap** (LAN-only), streamed in **64 KiB** chunks with `Range`/`.part` resume + **end-to-end SHA-256**; PC Outbox streams directly from source (or hardlink) for files > **16 MiB** instead of blocking `web::serve` with a full copy; Android auto-downloads Outbox files ≤ **100 MiB**, prompts tap-to-download for > **100 MiB**. | Apple Universal Clipboard lazy fetch; PairDrop 64 KiB streaming; Pushbullet/Join thumbnail-first; Syncthing block hash + `minDiskFree`. | **RAM:** flat **<256 KiB** per transfer (eliminates 50 MiB capture buffer & 2 GB outbox copy stall). **Speed:** saturates Wi-Fi without blocking UI. |
| **Tombstone lifetime & conflicts** | Keep **30-day** tombstone retention (`sqlite/sync.rs:43`) with automatic `full: true` fallback past `floor`. Add **`base_rev`** optimistic check on category rename (if `pc_rev > base_rev`, PC wins and phone notifies). On `403`/`404` category gone during offline `AddTextItem`/`AddFileItem` replay: **never delete** — re-route into an auto-created `"Recovered from phone"` shared category (or keep in "Unsynced" quarantine for user to pick a category). | Syncthing "never silently lose user data" invariant; SQLite monotonic rev model. | **RAM/Disk:** <50 KiB for 30d tombstones. |
| **Timeouts, keepalives & discovery** | • **TCP:** enable `SO_KEEPALIVE` (`idle = 20s`, `interval = 5s`, `count = 3`) on both PC `lan_http` and Android `LanHttp`; long-poll `wait = 25s` (foreground) / `45s` (FGS), read timeout `wait + 10s`; connect timeout `1500 ms` with **parallel Happy-Eyeballs probing** (max 3 concurrent) on filtered non-virtual NICs.<br>• **Discovery:** lightweight **mDNS (`_cloudwind._tcp.local`)** or **UDP beacon/probe** carrying only `{device_fp_prefix, port}` — authenticates strictly via existing pinned TLS cert fingerprint (zero new trust model). Re-discovers PC automatically in <2s after DHCP IP change. Bind ALL LAN sockets (`LanSession`, `SendQueue`, `ShelfSync`) to the Wi-Fi `Network.socketFactory` so Android VPNs never break LAN sync. | LocalSend / KDE Connect / Sefirah UDP/mDNS discovery; KDE Connect 30s keepalive; Android `Network.socketFactory` best practice. | **RAM:** <100 KiB (single UDP socket, zero heavy mDNS daemon if using minimal UDP/NSD). **Battery:** zero background scanning (only probe on connect miss / Wi-Fi change). **Speed:** reconnect drops from 6s+ to <500 ms. |

---

### 2. Ranked Findings

#### P0 — Data Loss, Duplication, Corruption, Crash, or Cross-Device Leak

1. **[P0-1] Permanent FIFO queue jam on HTTP 400 / 413 / 500 / 403 in `ShelfOpReplayer`**
   - **Problem:** Any permanent error (oversized >50 MiB file returning `413`, bad input `400`, server `500`, or `403` on `createCategory`) throws `IOException`/`LanUnavailable`. `ShelfOpReplayer.replayAll` halts on `ops.first()` with `stoppedByNetwork = true`, permanently wedging every subsequent phone→PC shared-category edit forever with zero user feedback.
   - **Evidence:** `SendToPcActivity.kt:172-194`, `ShelfSync.kt:343, 386, 412, 424, 448-449, 475, 487`, `ShelfMirrorLogic.kt:299, 388-392`, `ShelfSyncManager.kt:100-103`. Proven by `@Ignore` test `audit_http_413_too_large_does_not_permanently_jam_subsequent_pending_ops` in `ShelfMirrorLogicTest.kt:243-287`.
   - **Concrete Fix (`M`):**
     1. Pre-check file size (≤50 MiB file / ≤64 MiB image / ≤1 MiB text) and `StatFs` free space in `SendToPcActivity.kt` before staging; offer Quick Send fallback above limit.
     2. Introduce typed `ShelfOpPermanentError(status, code)` in `android/core/.../ShelfSync.kt` for `400`/`413`/`422`/`403(private_category)` and bounded retry count (e.g., 5 retries) for `5xx`.
     3. Add `state` (`pending | failed`) + `error` columns in `ShelfDb.kt` so `ShelfOpReplayer` quarantines failed ops (keeping staged file until user dismisses/retries) and continues replaying remaining ops.
   - **RAM / Speed Impact:** Neutral RAM; eliminates infinite retry loops and repeated multi-MB upload attempts.

2. **[P0-2] Deleting a promoted Quick Send item moved into a shared category returns `HTTP 500` (and jams Android)**
   - **Problem:** Moving a Quick Send drop into a shared category promotes it to `DropMode::Save` (`shelf_api.rs:280`), but `AgentShelfApi::delete` (`shelf_api.rs:333-335`) still calls `drops.delete_quick(&drop_id)` which rejects `DropMode::Save` (`drops.rs:385-387`), returning `500 internal` on phone delete and failing PC delete too.
   - **Evidence:** `shelf_api.rs:276-282, 331-339`, `drops.rs:380-397`, `shelf_sync.rs:805-814`. Empirically reproduced (`left: 500, right: 204`) by `audit_deleting_promoted_quick_send_in_shared_category_returns_204` in `shelf_sync_tests.rs:505-545`.
   - **Concrete Fix (`S`):** In `crates/cloudwind-agent/src/shelf_api.rs` (`AgentShelfApi::delete`), check whether the drop is still `DropMode::Quick`; if already promoted (`DropMode::Save`), remove the Shelf row via `self.bridge.store().delete(id)` (leaving the user's saved file in `Received/` intact) instead of calling `drops.delete_quick`.
   - **RAM / Speed Impact:** Zero overhead.

3. **[P0-3] Silent permanent data loss when offline-queued items target a deleted or privatized category**
   - **Problem:** If a user adds a photo/file/note to a shared category offline, and the category is deleted or made private on PC before reconnect, `ShelfOpReplayer` catches `ShelfCategoryPrivate`/`ShelfCategoryNotFound` and **silently deletes the staged file and drops the op**.
   - **Evidence:** `ShelfMirrorLogic.kt:374-385`.
   - **Concrete Fix (`M`):** In `ShelfMirrorLogic.kt` + `ShelfDb.kt`, never delete staged payloads on `403`/`404` for `AddTextItem`/`AddFileItem`. Quarantine the op as `needs_category` (preserving staged file) and show a clickable banner/notification letting the user pick another category or Quick Send it (or auto-route to a fallback `"Unsorted"` shared category per Owner Decision #2).
   - **RAM / Speed Impact:** Zero runtime RAM cost.

4. **[P0-4] `lan_http.rs` drains unbounded rejected body (e.g., 2 GB on `413`) for authenticated requests**
   - **Problem:** `lan.rs:643` marks authenticated requests `trusted = true`. When any handler rejects a huge body without reading it (e.g., `413 too_large` in `shelf_sync.rs:722`), `lan_http.rs:140` skips the `DRAIN_LIMIT` (1 MiB) check and calls `drain(&mut conn, left)` — pinning a `lan-conn` worker thread (1 of 32) for up to `120s` or draining gigabytes! Also `left > 0` runs before `if !keep { break }`.
   - **Evidence:** `lan_http.rs:138-147`, `lan.rs:643`, `shelf_sync.rs:722`. Empirically reproduced (`Os { code: 10060, TimedOut }`) by `audit_trusted_413_closes_connection_instead_of_draining_oversized_body` in `shelf_sync_tests.rs:553-603`.
   - **Concrete Fix (`S`):** In `crates/cloudwind-agent/src/lan_http.rs:138-147`, always enforce `left > DRAIN_LIMIT` (1 MiB) regardless of `trusted`, and check `!keep` before draining; on `left > DRAIN_LIMIT` or `!keep`, call `lingering_close` and exit the connection loop immediately. Set `req.close_after()` on `413` responses.
   - **RAM / Speed Impact:** Prevents thread-pool starvation and wasted LAN bandwidth/CPU.

5. **[P0-5] Cross-device data leak across unpair (`SendQueue` on Android + `Outbox` on PC) & multi-phone Outbox clobbering**
   - **Problem:** (a) Android `unpair()` and `RevocationHandler.handleRevoked()` cancel `SendScheduler` but never delete `filesDir/send_queue/`; pairing a *new* PC later uploads the old PC's queued Quick Send files to the new PC! (b) PC unpairing the last phone clears `phone_seen` but leaves `state/outbox/` pending items intact for any newly paired phone. (c) `outbox.rs` uses a single global `PHONE_ID = "cloudwind-phone"` across all paired phones, so Phone A acking an item deletes it before Phone B receives it.
   - **Evidence:** `MainViewModel.kt:681-701`, `RevocationHandler.kt:20-34`, `web.rs:970-983`, `outbox.rs:17, 456-515`.
   - **Concrete Fix (`M`):**
     1. Add `SendQueue.clearAll(ctx)` deleting `filesDir/send_queue/` and call it from `MainViewModel.unpair()` and `RevocationHandler.handleRevoked()`.
     2. On PC unpair (`web.rs:975`), clear pending outbox items targeted at the revoked `device_id` (or all if last phone) and call `outbox.ready.notify_all()` + `shelf_sync.wake()`.
     3. Key `Outbox` queues by paired `device_id` (`paired_devices.rs`) instead of global `PHONE_ID`.
   - **RAM / Speed Impact:** Negligible RAM; reclaims leaked disk space immediately on unpair.

6. **[P0-6] Quick Send Phone→PC duplicates files on post-commit Wi-Fi drop**
   - **Problem:** `PUT /lan/v1/file/<sha>?delivery=quick` commits via `drops.place` (`lan.rs:456`, `cloud_id: None`) and deletes `.part`. If Wi-Fi drops before `200 OK` reaches Android, `SendQueue.kt:483-492` queries `/plan` (sees `offset = 0`) and re-uploads from byte 0, creating `file (1).ext` and a duplicate Shelf card/auto-reveal.
   - **Evidence:** `lan.rs:312-318, 448-463`, `SendQueue.kt:460-493`.
   - **Concrete Fix (`S`):** Pass `SendJob.id` as `?client_id=<job.id>` on `PUT /lan/v1/file/<sha>?delivery=quick` and record a bounded recent `(client_id -> drop_id)` ring/table (e.g., last 512 IDs or 24h) in `DropStore`/`State` so retries of an already-placed `job.id` return `200 Stored` idempotently.
   - **RAM / Speed Impact:** ~32 KiB RAM; eliminates duplicate uploads and duplicate files.

7. **[P0-7] Missing SHA-256 integrity checks on PC→Phone downloads (`Outbox` & `ShelfCache`) + missing `expectedSize` / free-space guard in `ShelfCache`**
   - **Problem:** Neither `outbox.rs` nor `ShelfCache.fetchFullFile` verifies SHA-256 on downloaded files. `ShelfCache.kt:80-142` also skips `StatFs` free-space checks, skips `res.total == expectedSize` validation, and leaves oversized files permanently in cache (`keep = dst`). If a PC `FileMode::Reference` file is edited between `Range` resume chunks, Android silently saves a corrupted hybrid file.
   - **Evidence:** `outbox.rs:47-55, 588-625`, `OutboxReceiver.kt:341-370`, `ShelfCache.kt:80-142`, `shelf_sync.rs:640-690`.
   - **Concrete Fix (`M`):** Include `sha256` (and `ETag` = sha256/mtime+size) in Outbox items and `/shelf/items/{id}/file` responses (`If-Range` on `Range` requests); compute streaming SHA-256 on Android while writing (`MessageDigest`), restart from 0 on mismatch/412, and add `StatFs` check (`needed + 128 MiB`) + size cap (route >64 MiB to Downloads) in `ShelfCache.kt`.
   - **RAM / Speed Impact:** <1 KiB RAM (streaming digest); negligible CPU (~200+ MB/s SHA-256 on ARMv8 Crypto).

8. **[P0-8] PC Outbox copies multi-GB files synchronously on the single-threaded `web::serve` loop with no disk cap**
   - **Problem:** Sending a 2 GB file from PC to phone runs `outbox.enqueue` synchronously inside `web::serve` (`web.rs:1045-1056`, `outbox.rs:344-403`), freezing all local UI/API requests during the 2 GB copy, doubling disk usage without checking free space, and imposing no queue byte/item cap.
   - **Evidence:** `web.rs:1045-1056`, `outbox.rs:344-403`.
   - **Concrete Fix (`M`):** Enforce Outbox caps (200 items / 2 GiB total) and check free disk space; for files >16 MiB, store a verified reference (path + size + mtime + SHA-256) or copy asynchronously on a background worker thread rather than blocking `web::serve`.
   - **RAM / Speed Impact:** Eliminates UI freeze and halves disk I/O for large sends.

---

#### P1 — User-Visible Wrong or Slow Behavior

9. **[P1-1] Shared categories do NOT sync via Instant Receive and stall for 15+ min after off-Wi-Fi shares**
   - **Problem:** (a) `InstantReceiveService.kt:103-114` only long-polls `/lan/v1/outbox/events` — PC→phone shared-category additions wait 15+ min (or hours in Doze) when the app is closed even with Instant Receive enabled. (b) `SendToPcActivity.kt:280` calls `OutboxScheduler.checkSoon` (`NetworkType.NOT_REQUIRED`, `ExistingWorkPolicy.KEEP`), which runs immediately off-Wi-Fi, skips sync, and returns `Result.success()` (`OutboxReceiver.kt:466-470`), failing to trigger when the phone returns to Wi-Fi!
   - **Evidence:** `InstantReceiveService.kt:103-114`, `OutboxReceiver.kt:410, 420-429, 466-470`, `SendToPcActivity.kt:280`.
   - **Concrete Fix (`M`):**
     1. Expose `shelf_rev` (or `shelf_changed`) in `/lan/v1/outbox/events` (or add a single multiplexed `/lan/v1/events?since_shelf=<cursor>&wait=45` endpoint in `lan.rs` waking on both `outbox.ready` and `shelf_sync.changed`) so `InstantReceiveService` triggers `ShelfSyncManager.syncOnce(waitSecs = 0)` on Shelf bumps with **zero extra TCP connections**.
     2. Add a Wi-Fi-constrained `ShelfSyncScheduler.enqueuePending(ctx)` using `NetworkRequest.Builder().addTransportType(TRANSPORT_WIFI).addTransportType(TRANSPORT_ETHERNET).build()` + `ExistingWorkPolicy.APPEND_OR_REPLACE` (mirroring `SendScheduler` at `SendQueue.kt:507-521`).
   - **RAM / Speed Impact:** Zero extra sockets/threads; drops closed-app PC→phone category sync from 15m–hours to <1s (with Instant Receive) and off-Wi-Fi→home phone→PC sync from 15m to <5s.

10. **[P1-2] No LAN discovery — DHCP IP change permanently breaks connectivity until re-pair**
    - **Problem:** `LanSession.kt:93-96` probes only `lastLanHost` + QR `lanAddrs`. A PC DHCP lease change, router swap, or mobile hotspot leaves the phone permanently disconnected.
    - **Evidence:** `LanSession.kt:93-106`, `lib.rs:289-299`.
    - **Concrete Fix (`M`):** Add minimal LAN discovery (UDP broadcast/multicast responder on a dedicated port or Android `NsdManager` + lightweight Rust mDNS responder) advertising only `{fp_prefix, port}` — invoked on Android **only** when `lastLanHost` fails or Wi-Fi network changes. The discovered IP is still verified by the existing pinned TLS certificate fingerprint (zero security weakening).
    - **RAM / Speed Impact:** <100 KiB RAM; zero steady-state battery (on-demand probe only).

11. **[P1-3] Multi-NIC virtual adapters cause 6s+ reconnect stalls; Android VPN breaks `LanSession`**
    - **Problem:** (a) `lib.rs:289-299` `local_addrs()` includes WSL, Hyper-V, Docker, VirtualBox, and VPN adapters unfiltered; `LanSession.kt:97-104` probes them sequentially (`1500 ms` timeout each) under `@Synchronized`. (b) `LanSession.kt:72, 98` uses `Device.onLocalNetwork` (`cm.activeNetwork`) and unbound `Socket()`, failing whenever a full-tunnel Android VPN is active even though `InstantReceiveService` succeeds via Wi-Fi `Network.socketFactory`.
    - **Evidence:** `lib.rs:289-299`, `LanSession.kt:67-106`, `Device.kt:23-32`, `InstantReceiveService.kt:129`.
    - **Concrete Fix (`M`):**
      1. In `crates/cloudwind-agent/src/lib.rs`, filter out virtual/tunnel adapter names (`vEthernet`, `WSL`, `Docker`, `Tailscale`, `WireGuard`, `Loopback`) or sort physical Wi-Fi/Ethernet NICs first.
      2. In `LanSession.kt` + `Device.kt`, resolve an active non-VPN Wi-Fi/Ethernet `Network` via `ConnectivityManager.allNetworks` / `NetworkCallback` and pass `network.socketFactory::createSocket` to `LanClient`; probe up to 3 candidates in parallel (first pinned-TLS success wins).
    - **RAM / Speed Impact:** Cuts reconnect latency from ~6s to <200 ms; fixes LAN sync behind VPNs.

12. **[P1-4] Manual "Sync Clips Now" silently fails (`Outcome.Busy`) while foreground long-poll is active**
    - **Problem:** Foreground `syncWhileVisible` holds `ShelfSyncManager.syncLock` for up to 25s during `shelfChanges(wait=25)`. Tapping "Sync Clips Now" calls `syncOnce(waitSecs = 0)` which hits `syncLock.tryLock() == false` → `Outcome.Busy`, doing nothing while UI toasts `"Syncing with PC…"`.
    - **Evidence:** `MainViewModel.kt:255-262, 296-305`, `ShelfSyncManager.kt:69, 108`.
    - **Concrete Fix (`S`):** Add an `interruptPoll()` / `CancelSignal` on the active foreground long-poll (or only hold `syncLock` during DB apply/replay, not across the 25s HTTP wait) so manual sync immediately interrupts the idle wait, runs replay+pull, and reports actual success/error to the user.
    - **RAM / Speed Impact:** Zero RAM; instant manual sync response.

13. **[P1-5] PC clipboard/drop file capture buffers up to 50 MiB whole-file into RAM**
    - **Problem:** `capture.rs:696-700` calls `read_bounded_file(&source_path, 50 MiB)` allocating a contiguous `Vec<u8>` up to 50 MiB in heap RAM just to hash and copy a file (directly contradicting Priority #1: runtime memory).
    - **Evidence:** `crates/cloudwind-shelf-core/src/capture.rs:696-700`, `sqlite/mod.rs:404-439`.
    - **Concrete Fix (`S`):** Stream directly from `File::open(&source_path)` through `SqliteStore::write_owned_file_from` (which already streams in 64 KiB chunks while hashing SHA-256 at `sqlite/sync.rs:345-397`!), then dedupe and delete temp file if duplicate.
    - **RAM / Speed Impact:** **−50 MiB peak RAM** on file capture; faster (single pass, no giant realloc).

14. **[P1-6] Phone→PC `AddFileItem` has no resume, no op compaction, and blind replay-wins on category rename**
    - **Problem:** (a) Uploading a 50–64 MiB category file restarts from byte 0 on any Wi-Fi drop (`ShelfSync.kt:405-417`). (b) Creating and deleting an item while offline still uploads the whole file then immediately deletes it (`ShelfMirrorLogic.kt:296-373`). (c) Offline category rename replays before pull with no `base_rev`, clobbering newer PC renames (`ShelfSyncManager.kt:94`, `sqlite/sync.rs:473`).
    - **Evidence:** `ShelfSync.kt:405-417`, `ShelfMirrorLogic.kt:296-373`, `ShelfSyncManager.kt:94`, `sqlite/sync.rs:473-507`.
    - **Concrete Fix (`M`):**
      1. Compact `pending_ops` on enqueue/before replay (collapse `Create+Delete`, coalesce consecutive `UpdateCategory`/`UpdateItem` for the same ID).
      2. Add optional `base_rev` to `POST /lan/v1/shelf/categories/{id}/update`; if `current_rev > base_rev`, return `409 conflict` with current server category so Android adopts PC's newer name.
      3. Support `offset` / `.part` resume keyed by `client_id` on `POST /lan/v1/shelf/items` (reusing `lan.rs` `.part` logic) for files >4 MiB.
    - **RAM / Speed Impact:** Saves wasted Wi-Fi bandwidth and prevents lost category renames.

15. **[P1-7] Missing TCP keepalives + delayed revocation on active transfers/long-polls + indistinguishable cert-pin mismatch**
    - **Problem:** (a) Half-open Wi-Fi drops stall `InstantReceiveService` for 75s and PC worker threads for 25–120s due to missing `SO_KEEPALIVE`. (b) Revoking a phone (`web.rs:970-983`) does not wake parked long-polls (up to 60s) and never rechecks auth mid-transfer. (c) TLS certificate pin mismatch throws generic `LanUnavailable` (`LanHttp.kt:69-72`), indistinguishable from "PC offline".
    - **Evidence:** `lan_http.rs:112-117`, `LanHttp.kt:69-72`, `web.rs:970-983`, `lan.rs:423-435`, `outbox.rs:610-635`.
    - **Concrete Fix (`S/M`):**
      1. Set `SO_KEEPALIVE` (`20s` idle, `5s` interval) on PC `TcpStream` (via `socket2`) and Android `Socket`.
      2. Check `paired_devices.is_valid(device_id)` periodically during chunked uploads/downloads (every ~1 MiB) and wake `outbox.ready` + `shelf_sync.changed` on revoke.
      3. Throw a distinct `LanPinMismatch` exception on SHA-256 pin failure and surface *"PC security identity changed — please re-pair"* in Android UI.
    - **RAM / Speed Impact:** Frees dead sockets/threads 3–5× faster; immediate revocation.

16. **[P1-8] `OutboxWorker` caps at 100 items per 15-min run; `SendQueue` lacks TTL/cap; no Windows Firewall / AP isolation guidance**
    - **Problem:** `OutboxWorker` (`OutboxReceiver.kt:446`) fetches at most 100 items and exits; bursts >100 stall 15 min per batch. `SendQueue` has no cap/TTL. Windows `install.rs` adds no firewall rule and Android gives no diagnostic when Public Wi-Fi firewall or AP isolation blocks port `47615`.
    - **Evidence:** `OutboxReceiver.kt:446`, `outbox.rs:21`, `SendQueue.kt:175-285`, `install.rs`.
    - **Concrete Fix (`S/M`):** Loop `OutboxReceiver.check` while `offered == 100 && total < 500 && !shouldStop()`; add 100-item / 2 GiB / 7-day cap to `SendQueue`; register Windows Firewall inbound TCP rule for `cloudwind-agent.exe` in `install.rs` (or surface Public-profile firewall & AP-isolation troubleshooting hint when PC is unreachable on Wi-Fi).
    - **RAM / Speed Impact:** Zero extra RAM; drains bursts in one wake-up.

---

#### P2 — Polish & Efficiency

17. **[P2-1] `MainActivity` 4-second polling timer re-reads entire `ShelfDb` + stats thumbnails while idle**
    - **Problem:** `MainActivity.kt:200-206` calls `vm.refresh()` every 4 seconds unconditionally while resumed, hitting SQLite and filesystem `File.exists()` even when nothing changed.
    - **Evidence:** `android/app/src/main/kotlin/dev/cloudwind/app/MainActivity.kt:200-206`.
    - **Concrete Fix (`S`):** Replace 4s polling with an in-process `StateFlow`/callback triggered by `ShelfSyncManager`, `OutboxReceiver`, and local mutations.
    - **RAM / Speed Impact:** Cuts foreground idle CPU/GC wake-ups to near zero.

18. **[P2-2] Per-item `fsync` storms in `outbox.rs` and `OutboxStore` during bursts**
    - **Problem:** `outbox.rs:402` rewrites+fsyncs `queue.json` per enqueue; `OutboxReceiver.kt:85-160` rewrites full `received.tsv` + `delivered.tsv` per delivered item.
    - **Evidence:** `outbox.rs:344-403`, `OutboxReceiver.kt:85-160`.
    - **Concrete Fix (`S`):** Batch multi-item enqueues into one `persist()` call in `outbox.rs` (already accepts `Vec<Outgoing>`—just move `persist` outside any per-item loop and debounce ack persistence); append-only or batch-flush `OutboxStore` at end of `check()`.
    - **RAM / Speed Impact:** 10× faster burst throughput; lower flash wear.

19. **[P2-3] Same-second `.part` filename collision in `SqliteStore::write_owned_file` & Windows `inbox::random_id()` entropy**
    - **Problem:** (a) `sqlite/mod.rs:416` uses `now_secs()` (1-second resolution) for `.part` temp names (`<clean>.<secs>.part`), allowing concurrent uploads of identical filenames within 1 second to collide. (b) `inbox.rs:50-60` attempts `File::open("/dev/urandom")` (always fails on Windows) and falls back to `SystemTime::now().as_nanos()`.
    - **Evidence:** `crates/cloudwind-shelf-core/src/sqlite/mod.rs:416`, `crates/cloudwind-agent/src/inbox.rs:50-60`.
    - **Concrete Fix (`S`):** Append a monotonic `AtomicU64` + PID (or `OsRng` hex) to `.part` names in `sqlite/mod.rs:416`; replace `inbox::random_id()` with `rand::rngs::OsRng` (already a dependency in `outbox.rs:14`).
    - **RAM / Speed Impact:** Zero RAM; eliminates race & wasted Windows open syscall.

---

### 3. Owner Decisions Needed

| # | Decision | Options | Recommended Default |
|---|---|---|---|
| **1** | **Instant Receive scope** | (A) Extend existing opt-in `InstantReceiveService` to wake on **both** Quick Send Outbox and Shared Categories via one multiplexed `/lan/v1/events` stream. (B) Keep Instant Receive Quick-Send-only. | **(A)** — Zero extra connections/battery; matches user expectation that "Instant Receive ON" means instant LAN sync across the app. |
| **2** | **Orphaned offline category adds (`403`/`404`)** | (A) Auto-create/route to a `"Recovered from phone"` shared category on PC so the item still lands immediately. (B) Keep quarantined in Android "Unsynced" banner until user picks a new category or deletes. | **(B)** with one-tap "Move to category" / "Quick Send" — avoids unexpected categories appearing on PC while guaranteeing zero data loss. |
| **3** | **Files >50 MiB in Phone "Add to category"** | (A) Refuse pre-staging with one-tap **"Quick Send to PC instead"** button. (B) Raise shared-category file cap (e.g., to 250 MiB with resumable upload). | **(A)** — Keeps Shelf database/cache lean on phones (RAM/storage #1 priority) while giving a seamless path for large files via resumable Quick Send. |
| **4** | **Large PC→Phone Outbox files (>100 MiB)** | (A) Auto-download eagerly on Wi-Fi as today (once SHA-256 + free-space guard are in place). (B) Show notification and require tap-to-download for files >100 MiB. | **(A)** for ≤100 MiB, **(B)** above 100 MiB — prevents surprise gigabyte writes to phone storage when user accidentally sends a big folder/video. |
| **5** | **Multi-phone Outbox targeting** | (A) Per-device outbox queue (PC Send picker selects a specific phone, or "All paired phones" fans out per-device acks). (B) Enforce single paired phone only. | **(A)** — `paired_devices.rs` already supports multiple phones; per-device ack tracking is a small, clean change that prevents silent clobbering. |
| **6** | **LAN IP-change discovery mechanism** | (A) Lightweight custom UDP beacon/probe (same minimal footprint, zero extra crate/daemon, ~100 LOC Rust + Kotlin) verified by pinned TLS cert. (B) Standard mDNS/DNS-SD (`_cloudwind._tcp.local`, Android `NsdManager`). | **(B) mDNS/NSD** (or **(A)** if keeping Rust binary size strictly minimal — UDP probe adds ~0 KiB to binary and avoids Windows mDNS quirks). **Recommend (A)** given priority #3 (binary size) and zero-dependency reliability on Windows. |

---

### 4. Later (Out of Scope for Hardening Pass)

- **New sync features:** Full clipboard-history (non-categorized History lane) sync to phone; multi-PC mesh sync; selective per-category offline full-file pre-caching on Android; peer-to-peer Wi-Fi Direct / BLE fallback for AP-isolated networks (Quick Share / Apple Continuity style).
- **Security add-ons:** Mutual TLS (mTLS) client certificates; automatic periodic LAN token rotation; encrypted-at-rest SQLite (`SQLCipher`) on Android; forward-secret per-transfer keys beyond TLS 1.3.
- **Cloud relay expansion:** Any routing of Shelf categories or Quick Send through the Cloudflare Worker (strictly out of scope — cloud remains phone-backup only).
