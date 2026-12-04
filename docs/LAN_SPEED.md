# LAN transfer speed (direct link vs LocalSend)

Last measured: 2026-12-04. Goal (docs/DIRECTION.md): phone ↔ PC over Wi-Fi as fast as LocalSend, both ways.

## Summary

The PC side was not short of raw throughput: tiny_http moved ~600 MB/s over loopback. The time went into
**per-request and per-file costs** that add up on a phone. Each one cost 4–25 ms on this PC, and on Wi-Fi
every round trip also adds the network RTT. The old share flow also **read every file three times on the
phone** (copy into the queue, hash, upload) and sent files one by one, with a plan round trip for each.

After the changes:

- The PC server (Rust client, same as LocalSend's sender) moves big files **~1.8–2.3× faster than LocalSend's
  receiver** on the same machine (table below). For many small files it costs about half of LocalSend's
  per-file time or less.
- With the phone's client code (run on the JVM), a 100 KB file costs **1.2 ms** instead of 16–25 ms, and a plan
  round trip **0.2–0.3 ms** instead of 15.6 ms. Outbox downloads (PC → phone) run at 1.4–2.2 GB/s, with
  0.2–0.3 ms per small file (was 0.4–1.7 ms).
- On the phone, a shared file is read twice instead of three times. All files share **one** plan round trip,
  and two uploads run in parallel over kept-alive connections.

## How it was measured

Machine: i5-14600KF, Windows 11, NVMe SSD. Data: 1 × 1 GiB, 20 × 50 MiB, 500 × 100 KiB random files.
Everything runs on one PC. "LAN IP" (192.168.1.33) still goes through Windows' local stack, not over the air,
so these numbers show CPU and protocol overhead, not Wi-Fi. Wi-Fi (30–100 MB/s, 3–10 ms RTT) is the ceiling on
a real phone. That makes the per-request and per-file costs, and the number of round trips, what decides the
real-world gap.

| Harness | What it drives |
|---|---|
| `android/core/src/test/kotlin/dev/cloudwind/core/LanBench.kt` | The real `LanClient` (phone code, on the JVM) against the real agent binary: the old share flow (hash, plan, PUT per file), the new flow (one plan, 2 streams), and outbox downloads (`GET /lan/v1/outbox/{id}`). |
| `crates/cloudwind-agent/examples/lan_bench.rs` | A Rust client (rustls 0.23 via ureq) PUTting files into an agent binary, 1 or 2 streams. |
| `crates/cloudwind-localsend/examples/bench.rs` | This repo's LocalSend sender into its LocalSend receiver, 1 or 2 streams (the yardstick). |

Re-run:

```powershell
cargo build --release -p cloudwind-agent --features shelf --example lan_bench
cargo build --release -p cloudwind-localsend --example bench
target\release\examples\lan_bench.exe target\release\cloudwind.exe <folder> [--ip 192.168.x.y] [--parallel 2]
target\release\examples\bench.exe <folder> [--ip 192.168.x.y] [--parallel 2]
# JVM (phone code); CLOUDWIND_BENCH_DATA has big/ mid/ small/ subfolders
$env:CLOUDWIND_BENCH_BIN="...\cloudwind.exe"; $env:CLOUDWIND_BENCH_DATA="..."; $env:CLOUDWIND_BENCH_OUT="bench.txt"
cd android; .\gradlew :core:cleanTest :core:test --tests dev.cloudwind.core.LanBench
```

The LocalSend receiver limits a sender to 300 requests a minute, so its small-file runs use 2 × 250 files.

## Bottlenecks found

| # | Where | Cost (measured) | Fix |
|---|---|---|---|
| 1 | Phone client: `HttpsURLConnection` | 15.6 ms per plan or POST on a reused connection: the JDK probes it with a 1 ms read timeout (one Windows timer tick). Android's built-in client is a different implementation (OkHttp-based), so its behaviour can't be measured on a PC at all. With Nagle on, a small body also waits for the PC's delayed ACK. | `LanHttp`: own HTTP/1.1 client over the pinned `SSLSocket`. Keep-alive pool, `TCP_NODELAY`, head and first body bytes in one write. The same code runs on the JVM and on Android. |
| 2 | PC: tiny_http 0.12 + rustls 0.20 | 10–25 ms per PUT on a kept-alive connection; 1.7 ms per small GET; responses written in pieces. | `lan_http.rs`: per-connection thread on rustls 0.23 (the workspace's TLS stack), keep-alive, `TCP_NODELAY`, single-write responses, 256 KiB body reads. |
| 3 | PC: re-hash after receive | One full extra read of every file (1 GiB ≈ 0.6 s). | Hash while receiving. A resumed upload hashes only the prefix already on disk. |
| 4 | PC: `trim_memory()` after every file | Emptied the working set between back-to-back files, so the next request faulted it back in (several ms each). | Trim once, 3 s after the last transfer. |
| 5 | PC: Shelf index (SQLite, rollback journal, `synchronous=FULL`) | ~4 ms per received file (several fsyncs). LocalSend receives pay it too. | WAL + `synchronous=NORMAL`: 0.2–0.7 ms. |
| 6 | PC: `drops.json` overwrite + temp delete | 0.6 ms normally, up to 20 ms when files arrive back to back. LocalSend receives pay it too. | Atomic rename; the old overwrite stays as a fallback. |
| 7 | Phone share flow | Each file read 3× (stage copy, hash, upload); one plan round trip per file; strictly sequential. | Hash while staging (stored in the queue), one plan per batch, 2 parallel uploads. |

Things that were **not** bottlenecks:

- **No double encryption on the LAN.** Direct uploads and outbox downloads are raw bytes inside TLS (pinned
  certificate + auth token). Only the cloud fallback encrypts the payload (`Crypto.encrypt`), and the cloud
  inbox stays end-to-end encrypted.
- **Placement.** The PC renames the verified file into place (same volume). It copies only across drives.
- **Scheduling of user sends.** The share sheet sends immediately in the sheet's own coroutine. WorkManager
  (expedited, network constraint) only picks up leftovers and hand-offs. Backups wait out the 60 s new-photo
  grace period on purpose ("Back Up Now" skips it). The foreground-service budget only limits multi-hour
  backlogs. Backups never go through LocalSend.

## Results

### PC server, Rust client (rustls via ureq): Cloudwind before → after vs LocalSend

MB/s (ms per file). Over the LAN IP 192.168.1.33; loopback numbers are within ~10 %. The small set is 250 × 100 KiB
(two runs averaged).

| Set | Streams | Cloudwind before | Cloudwind after | LocalSend | After vs LocalSend |
|---|---|---|---|---|---|
| 1 × 1 GiB | 1 | 547 | **857** | 457 | 188 % |
| 20 × 50 MiB | 1 | 420 (125 ms) | **822 (64 ms)** | 395 (133 ms) | 208 % |
| 250 × 100 KiB | 1 | 7.1 (14.7 ms) | **12.0 (8.7 ms)** | 4.0 (25.6 ms) | 0.34× per-file cost |
| 1 × 1 GiB | 2 | 575 | **843** | 471 | 179 % |
| 20 × 50 MiB | 2 | 670 (78 ms) | **1384 (38 ms)** | 593 (88 ms) | 233 % |
| 250 × 100 KiB | 2 | 11.6 (8.9 ms) | **14.6 (7.0 ms)** | 7.7 (13.4 ms) | 0.52× per-file cost |

Most of the remaining ~7 ms per small file with this client is ureq's own request handling. With the phone
client code below, it is 1.2–2.6 ms.

### Phone client code (JVM) against the agent

Over the LAN IP; loopback is the same within noise. Before = base commit's `HttpsURLConnection` client against
the tiny_http agent. After = `LanHttp` client against the new agent.

| Measurement | Before | After |
|---|---|---|
| Plan round trip (tiny POST) | 15.6 ms | **0.28 ms** |
| Old flow, 1 × 1 GiB (hash + plan + PUT) | 473 MB/s | 430 MB/s (hash 0.67 s of 2.5 s; PUT alone 588 MB/s) |
| New flow, 1 × 1 GiB | – | **598 MB/s** |
| Old flow, 20 × 50 MiB | 276 MB/s, 190 ms/file | 480 MB/s, 109 ms/file |
| New flow, 20 × 50 MiB | – | **1099 MB/s, 48 ms/file** |
| Old flow, 500 × 100 KiB | 4.2 MB/s, **24.7 ms/file** (plan 9.8 + PUT 14.5) | 38 MB/s, 2.7 ms/file |
| New flow, 500 × 100 KiB | – | **83 MB/s, 1.23 ms/file** |
| Outbox download 1 × 1 GiB | 670 MB/s | **1377 MB/s** |
| Outbox download 20 × 50 MiB | 733 MB/s | **2177 MB/s** |
| Outbox download 500 × 100 KiB | 1.08 ms/file | **0.28 ms/file** |

Big-file numbers vary ±20 % between runs (page cache, CPU boost). At these rates, encryption on both ends and
disk writes share one CPU. Wi-Fi is the real ceiling.

"Old flow" is the old share sequence (hash, plan one item, PUT, per file). "New flow" is the new sequence (hash
already known from staging, one plan, 2 streams). "Before" is the base commit's client and server; "after" is
this change.

## Estimates for the phone-only parts (not measurable on this PC)

- **Hashing on the phone.** SHA-256 with ARMv8 crypto extensions runs at roughly 1–2 GB/s, and storage reads at
  0.3–1 GB/s. The old flow's separate hash pass cost one extra full read per file, ~1–3 s per GiB. It now happens
  inside the staging copy, which already reads every byte.
- **Staging copy (remaining gap to LocalSend).** The share sheet still copies a shared file into app storage
  before sending, so it survives the share permission ending. Expect ~1–3 s per GiB on UFS 3.x, against ~10–30 s
  to send that GiB over Wi-Fi: roughly 5–15 % on big single files, nothing noticeable for photos. Closing it would
  take a streaming upload that sends the digest after the body (a new versioned route). Left for later.
- **Round trips on Wi-Fi.** Old: per file, a plan round trip plus a PUT round trip, plus 10–25 ms of server stall,
  plus (on Android, unverified) possibly a new TLS handshake. That is ~30–60 ms per file at 5 ms RTT. New: one plan
  per batch, and each file's PUT answer overlaps with the other stream's upload. Expect ~1 RTT plus 1–2 ms per
  file.
- **Backups** (`SyncRunner`) keep their design: hashes are cached in the database, 50-item plan batches, files sent
  in order (dedupe has to be decided before upload). They gain from items 1–6.

## Compatibility

- **Protocol unchanged.** Same routes, query parameters, status codes and resume/dedupe rules. `hello` now reports
  `"v":2,"keepalive":true`; old phones only look at the status.
- **Old phone → new PC.** Checked with the old `HttpsURLConnection` client (`LanEndToEndTest`) against the new
  server. An answer sent before the body is read (409/423) no longer breaks the old client mid-write: the server
  drains authenticated bodies and keeps the connection.
- **New phone → old PC.** Checked with `LanEndToEndTest` against the base commit's agent. The client also handles
  tiny_http's chunked replies and `Connection: close`.
- **Outbox (docs/PHONE_OUTBOX.md).** Same contract (Range/206/416, fixed length, ack). `OutboxClientTest` and the
  agent's pinned-TLS outbox test pass.
- **Send queue manifest.** It gained an optional 8th column (SHA-256). Older versions ignore it; rows written by
  older versions are rehashed when sent.
- **Shelf database.** It now uses WAL (`shelf.db-wal`/`-shm` next to `shelf.db` while it is open).

## To verify on a real phone

1. Share 1 large video (≥1 GB) and 100+ photos to the PC with Cloudwind, then the same with LocalSend, on the same
   Wi-Fi. Compare wall time from tapping Send to "Saved to PC".
2. Turn Wi-Fi off mid-transfer, then back on: the send resumes (or falls back to the cloud) and nothing is stored
   twice.
3. Leave the app idle for a minute, then send again: the first request after idle must not fail (stale
   keep-alive connections are retried once).
4. PC → phone: queue a large file and a dozen small items from the Shelf. They arrive at Wi-Fi speed, and the
   heads-up notification still works.
5. Back up a folder with "Back Up Now": dedupe still reports already-present files and nothing is sent twice.
