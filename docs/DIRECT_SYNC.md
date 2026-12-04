# Direct sync (phone ⇄ PC over the home network) — plan

Set up a Worker to enable photo and file backup. Backup can use the encrypted cloud inbox when the PC is unreachable. Quick Send, shared-category
sync, and PC-to-phone sends transfer over LAN. Quick Send keeps pending items on the phone until the PC is reachable.

For old app versions that already uploaded a share, the PC identifies it by its encrypted delivery metadata
and skips future downloads of that object. The original stays pending in the inbox without a backup receipt.

## Principles
1. **One route per file at a time.** No racing cloud against LAN on the same file. Parallelism is across *different*
   files: the phone sends phone-only files directly while the PC pulls files already in the cloud.
2. **The PC arbitrates.** The phone asks "I have these; which do you want?" The PC owns the ledger of what it has
   (SHA-256 set), so duplicates, already-pulled and already-in-cloud files cost no bytes.
3. **The cloud copy is a cache.** When a file arrives directly, the PC marks its cloud object synced, so it can be evicted.
4. **Gates only restrain big files.** Small files always go (within cloud limits).

## Protocol (LAN, v1) — HTTPS, pinned self-signed certificate
- The PC generates a certificate once. The phone pins its SHA-256 fingerprint from the QR and enrolls over the LAN.
- **Pairing QR v2** uses `cloudwind://pair/<base64url(JSON)>`. The JSON carries `v:2`, fingerprint `f` (32 raw bytes),
  single-use offer `t` (16 random bytes), PC name `n`, and candidate IPv4 addresses `a` (four bytes per address in
  network order). Binary fields use unpadded base64url. Port `p` defaults to 47615 when absent. When backup is set up,
  the QR also carries the shared library key `k`, Worker URL `u`, and backup token `b`. Android continues to read
  v1 QR codes and stored pairings. A LAN-only v2 phone uses its enrolled LAN bearer token and stores no library key.
- **Per-phone enrollment (`POST /lan/v1/pair`)**: over the pinned TLS connection, a newly paired phone redeems the QR's single-use `pair_token` (along with its `device_name`). The PC mints a stable `device_id` (`dev-<16 hex>`) and a random 32-byte `lan_token`, stores only its SHA-256 hash in `state/paired_devices.json` (mode `0600` on Unix), and returns `{v, device_id, lan_token, pc_name}`. If the phone scans the QR while away from home Wi-Fi, it keeps `pair_token` encrypted in `SecureStore` and redeems it on first LAN contact.
- **Auth**: `Authorization: Bearer <lan_token>` on every LAN request (in-memory constant-time lookup against active hashes, no extra round trips). Revoked phones receive `401 {"error":"device_revoked"}` on every LAN route (`/hello`, `/plan`, `/file/*`, `/outbox*`, `/shelf/*`).
- **Migration from legacy shared-key pairing**: older phones authenticate with `Authorization: Bearer HMAC-SHA256(library_key, "cloudwind/lan-auth/v1")`. On upgrade (before `paired_devices.json` exists), the PC represents the existing pairing as one `"legacy"` device record so already-paired phones keep working uninterrupted. Unpairing `"legacy"` disables the shared-key LAN token without affecting phones paired with per-device tokens. On a fresh PC where no legacy phone exists, pairing a phone via `POST /lan/v1/pair` automatically disables the legacy shared-key LAN fallback so a revoked phone can never fall back to `HMAC(library_key)`.
- **Device names**: the phone sends `X-Cloudwind-Device-Name` on every LAN request (the PC also supports a PC-side label override via the Devices page). The PC advertises its name in the pairing QR, `POST /lan/v1/pair`, `GET /lan/v1/hello` (`pc_name`), and the `X-Cloudwind-Pc-Name` response header on authenticated LAN replies.
- **Cloud fallback gap**: per-device credentials and revocation currently apply to the **LAN link** only. The Cloudflare Worker inbox still authenticates phones with one shared `PHONE_TOKEN` and decrypts `.cwnd` backups with the shared `LibraryKey`. Revoking a phone on the PC immediately blocks all LAN access (outbox, shelf sync, direct uploads) and instructs the Cloudwind Android app to clear its stored credentials and stop background sync, but a malicious or modified client that kept a copy of `PHONE_TOKEN`/`LibraryKey` could still reach the cloud Worker until `PHONE_TOKEN` and `LibraryKey` are rotated.
- Files go raw over TLS (the LAN is not an untrusted store, so no `.cwnd` wrapping); the SHA-256 is verified on arrival.

| Call | Purpose |
| --- | --- |
| `POST /lan/v1/pair` | redeem single-use `pair_token` from QR for per-phone `{device_id, lan_token, pc_name}` |
| `GET /lan/v1/hello` | liveness + protocol version + `pc_name` + `device_id` |
| `POST /lan/v1/plan` | phone sends `[{id, sha256, size, name, modified, object_id?}]`; PC replies `have[]`, `cloud[]` (PC will pull these), `want[{id, offset}]` (send me these, resume at `offset`) |
| `PUT /lan/v1/file/<sha256>?offset=N&size=S&name=…&modified=…&object=…` | append bytes; PC verifies hash at the end, places the file atomically, marks the cloud object synced |

Partial files live on the PC keyed by hash, so a dropped connection resumes from the byte the PC actually has.

## Finding the PC
Pairing uses the addresses in the QR. Shared LAN features use those addresses and the last working address.
Pair again with a fresh QR if the PC's address changes and the phone cannot reconnect.
For backup, the phone can request an address hint using the phone bearer token (`GET /v1/lan`, no request body).
The PC publishes it with the agent bearer token (`PUT /v1/lan`) as `{"payload":"<base64url ciphertext>"}`.
Decrypted with the shared library key, the payload is a Cloudwind envelope named `lan` containing the PC's local
addresses (`addrs`), LAN port (`port`), and Unix publication time (`at`). The Worker returns the opaque payload
and its own plaintext `updated_at` timestamp. Only the payload is decoded by the phone. All transfers still
require a successful pinned TLS connection to the PC.

Quick Send uses the cached LAN connection, last working address, or QR addresses. It queues files in app-private
storage and retries through WorkManager on Wi-Fi or Ethernet. To enable backup after LAN-only pairing, configure
backup on the PC, restart the agent, then unpair and scan a fresh QR in Android.

## Backup route choice (per file, just before it starts)
| Situation | Route |
| --- | --- |
| Home-only folder | LAN, else wait ("waiting for home network") |
| PC reachable | LAN (any size) |
| PC not reachable, small file | cloud, any connection |
| PC not reachable, big file | cloud if gates pass (Wi-Fi if enabled; charging **or** battery ≥ X% if enabled) |
| Too big for the cloud / inbox full | LAN, else wait |
| Already in cloud | nothing from the phone; PC pulls (or asks for it directly if it can't) |

Gates (all user-settable): "big" size (default 50 MB), Wi-Fi-only for big files (default on), battery gate on/off,
battery minimum 30–90 % (default 40). The battery gate also applies to big direct sends; the Wi-Fi gate does not.

## Failures
- Direct send drops: PC keeps the partial; retry ≈3× over ~a minute; then fall back to the cloud unless Home-only.
- Cloud upload in progress and the PC appears: finish if < 64 MB remain, else abort the cloud upload (frees its reserved
  quota) and go direct. A file switches route at most once per few minutes.
- Same bytes arrive by both routes: the PC stores one copy and confirms both (safety net, not the plan).
- PC asleep / phone away: nothing special; progress is saved, the stalled-backup warning still applies.

## Folders
Camera (`DCIM/…`) is cloud-OK by default. With "all folders" on, other folders default to **Home only**; each folder
can be flipped either way.

## Status
Steps 1–3 below are built and tested (Kotlin ⇄ real Rust agent over pinned TLS, plus live checks against the Worker). Not yet verified on a real phone / real home network.

## Build order
1. PC: LAN server + ledger + `cloudwind run` daemon (cloud pull + hint heartbeat).   *(tested against the real agent from Kotlin)*
2. Phone core: pinned LAN client, route planner + gates, cloud-upload abort.
3. App: hashing cache, route integration, gate settings, folder policy.
4. Later: mDNS discovery, optional extra address (Tailscale/WireGuard users), tray + start at login.
5. Android sharing offers **Quick Send to PC** and **Add to category** over the paired LAN link.
