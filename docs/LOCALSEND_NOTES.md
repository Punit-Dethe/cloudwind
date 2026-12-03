# Cloudwind LocalSend receiver

## Interoperability notes

- LocalSend v1.19.0 computes the fingerprint from the leaf certificate's DER bytes and formats the SHA-256 digest as 64 uppercase hexadecimal digits. Cloudwind emits the same format and accepts either hex case when comparing a fingerprint. Its certificate and key live together in a separate PEM file at the configured path. The v1.19.0 app uses the same identity as a TLS client and server. Cloudwind uses blocking rustls and httparse because the agent's tiny_http TLS adapter cannot expose the client certificate to the receiving policy. [Certificate implementation](https://github.com/localsend/localsend/blob/v1.19.0/packages/core/src/crypto/cert.rs) · [LocalSend HTTPS server](https://github.com/localsend/localsend/blob/v1.19.0/packages/core/src/http/server/mod.rs)
- IPv4 discovery uses UDP 224.0.0.167:53317 by default. Announcements include `alias`, `version`, `deviceModel`, `deviceType`, `fingerprint`, `port`, `protocol`, `download`, and `announce`. Cloudwind advertises protocol version `2.2`, desktop, HTTPS, and `download: false`. The announced port is the bound HTTPS port, including after a TCP port clash. A missing incoming `announce` flag means an announcement. `GET /info` and the register response omit `port` and `protocol`. [Discovery schema](https://github.com/localsend/localsend/blob/v1.19.0/packages/core/src/model/discovery.rs) · [Multicast sender](https://github.com/localsend/localsend/blob/v1.19.0/packages/core/src/multicast/mod.rs) · [HTTP schemas](https://github.com/localsend/localsend/blob/v1.19.0/packages/core/src/http/dto_v2.rs)
- Cloudwind answers an announcement with a unicast v2 register request to the datagram's on-link source IP and advertised port, pins HTTPS to the announced fingerprint, and sends its own client certificate. It can answer a peer advertising legacy cleartext HTTP with a cleartext v2 register request. If registration fails it multicasts `announce: false` so older peers can still discover it. Receiving files always requires HTTPS. Discovery and its outbound requests run only while discovery is enabled. Set `ReceiverConfig::discovery` to `None` to run HTTPS alone. [v2.2 protocol specification](https://github.com/localsend/protocol/blob/main/README.md) · [LocalSend registration client](https://github.com/localsend/localsend/blob/v1.19.0/packages/core/src/http/client/v2.rs)
- LocalSend v1.19.0 creates an inline message as one UTF-8 entry with `fileType: "text"`, the UTF-8 byte count in `size`, and the full text in `preview` up to 16 KiB. Cloudwind also accepts `text/plain` with optional MIME parameters. After approval it checks the byte count, computes the SHA-256 digest, verifies any supplied digest, calls `on_text`, and returns 204. The sender skips upload on that status. An ordinary text file, an oversized preview, and a multi-file offer use the upload flow. [Message selection](https://github.com/localsend/localsend/blob/v1.19.0/app/lib/provider/selection/selected_sending_files_provider.dart) · [Preview rules](https://github.com/localsend/localsend/blob/v1.19.0/app/lib/util/message_preview.dart) · [Sender](https://github.com/localsend/localsend/blob/v1.19.0/app/lib/provider/network/send_provider.dart) · [Receiver](https://github.com/localsend/localsend/blob/v1.19.0/app/lib/provider/network/server/controller/receive_controller.dart)

The LocalSend app is Apache-2.0. The protocol repository did not publish a license when checked. Cloudwind implements the wire behavior independently. [App license](https://github.com/localsend/localsend/blob/v1.19.0/LICENSE) · [Protocol repository](https://github.com/localsend/protocol)

## Receiver behavior

- Cloudwind serves only the five LocalSend v2 receiver routes. It supports IPv4 multicast, fixed-length and chunked requests, both forms of advertised v2.2 device metadata, and JSON extensions through ignored unknown fields. Legacy v1 receiver paths, IPv6 discovery, downloads, browser sending, and PC-to-peer transfers are outside WP-S2.
- `PromptPolicy` checks the optional PIN and auto-accepts a trusted fingerprint only when the sender proves possession of the corresponding TLS private key. Cert-less senders can request approval. If a TLS client presents a certificate and claims a different fingerprint, the request is rejected. The default policy prompts for all new devices and rejects on timeout. Repeated incorrect or missing PINs trigger a temporary lockout.
- Only one offer or session can be active. The receiver binds each session to the source IP and, when present, the TLS client fingerprint. It issues separate random tokens for selected files, supports parallel uploads, and expires inactive sessions. An authenticated peer can cancel its pending offer before it receives a session ID. Active transfers use the session ID to cancel.
- Default caps are 128 files, 4 GiB per file, 8 GiB per session, and 256 KiB of metadata. Failed or cancelled streams release their temporary files as their handlers exit. Verified files move from a partial path to a verified staging path before delivery. Directory components, control characters, and Windows device names are removed or neutralized before the sink sees a name. File type labels from the app that lack a precise MIME type map to `application/octet-stream`.

## Agent wiring

Add this optional dependency to `crates/cloudwind-agent/Cargo.toml` and append `"dep:cloudwind-localsend"` to the existing `shelf` feature.

~~~toml
cloudwind-localsend = { path = "../cloudwind-localsend", optional = true }
~~~

Declare the module in `crates/cloudwind-agent/src/lib.rs`.

~~~rust
#[cfg(feature = "shelf")]
mod localsend_glue;
~~~

After initializing `rt` in `daemon()`, start the receiver from the opt-in LocalSend branch. Keep the returned handle in daemon scope.

~~~rust
#[cfg(feature = "shelf")]
let _localsend = if localsend_enabled {
    let config = cloudwind_localsend::ReceiverConfig::new(
        state_dir.join("localsend-identity.pem"),
        state_dir.join("localsend-staging"),
    );
    let policy = Arc::new(cloudwind_localsend::PromptPolicy::new(
        trusted_fingerprints,
        localsend_pin,
    ));
    match localsend_glue::start(config, rt.clone(), drop_store.clone(), policy, prompt, text) {
        Ok(receiver) => Some(receiver),
        Err(err) => {
            rt.record_error(format!("LocalSend could not start: {err:#}"));
            None
        }
    }
} else {
    None
};
~~~

The Shelf integration supplies `localsend_enabled`, `trusted_fingerprints`, and `localsend_pin` from settings. The `prompt` callback enqueues a `ReceivePrompt` for the UI and returns immediately. The UI sends back `Decision` on the provided channel. The `text` callback stores the message as a Quick Send text payload and returns success when the store accepts it. The adapter places verified files through `DropStore::place` with `DropMode::Quick` and source `localsend`. The text callback receives the content directly and the agent activity feed records only that a message arrived.

## Manual checklist on Windows and a phone

1. Connect both devices to the same private Wi-Fi and enable HTTPS in LocalSend. Start the standalone example in PowerShell with `cargo run -p cloudwind-localsend --example receive -- .\LocalSend-Test`. The example accepts incoming offers and prints incoming messages to the console. Stop it with Ctrl+C.
2. If Windows Firewall prompts for the example, allow access on Private networks. If discovery works but sending fails, check that the HTTPS listener's printed TCP port is reachable from the phone.
3. With the phone app already running, start the example and confirm the phone lists **Cloudwind Shelf**. Restart the phone app with the example still running, refresh discovery, and check that the phone appears in the example's output and **Cloudwind Shelf** reappears on the phone.
4. Send a photo from the phone. Check the reported byte count and open the destination file. Send a short multiline message with non-ASCII characters. The sender should complete the send and the example should print one message event.
5. Restart the example with `cargo run -p cloudwind-localsend --example receive -- .\LocalSend-Test --reject`. Resend the photo and text. The phone should report rejection and the example should produce no new file or message event.
6. Start the official LocalSend app on the PC first with its default port, then restart the example without `--reject`. Confirm Cloudwind prints a different TCP port, both aliases are discoverable on the phone, and a photo sent to each device reaches the selected receiver. Repeat with the Windows Firewall rule disabled and re-enabled to check how discovery and transfer failures present.
7. Once the Shelf is wired, enable LocalSend, accept a photo and a text offer on the PC, and check both in Quick Send. Confirm the text card can be copied as text and that the photo lands in the configured Quick Send folder.

## Sending

`Receiver::sender()` returns a `Sender` that shares the receiver's TLS identity, device info, and peer list. It needs no async runtime. Each transfer runs on its own thread, and its upload workers run on their own threads.

### Peer registry

- `Receiver::peers()` (or `Sender::peers()`) lists the LocalSend devices this PC can send to. Each `Peer` carries `fingerprint` (uppercase hex, the stable id), `alias`, `device_model`, `device_type`, `addr`, `verified`, `online`, and `last_seen`. The registry is fed from three places. The receiver's discovery listener records multicast announcements. It also records the result of its unicast `/register` reply, which is verified because it is pinned to the announced fingerprint. Our HTTPS server records incoming `POST /register` calls, which are verified when the caller presents its client certificate. A subnet scan also feeds the registry.
- Entries are deduplicated by fingerprint, and this PC's own fingerprint is ignored. Only peers that advertise HTTPS, a non-zero port, and a SHA-256 fingerprint are kept, so legacy HTTP-only peers never appear. An unverified sighting such as a plain multicast packet cannot move a fresh verified entry to a different address.
- Liveness comes from `RegistryConfig` (`ReceiverConfig::registry`). A peer is marked offline 10 minutes after it was last seen and is forgotten after 60 minutes. Any reply from the peer during a send refreshes it. LocalSend apps announce only when they start or refresh, so call `Sender::scan_now()` when the shelf opens to refresh the list. The discovery thread prunes every 5 s, and `peers()` also prunes.
- `subscribe()` returns an `mpsc::Receiver<()>` that ticks whenever the visible list changes, so the agent can emit `ShelfEvent::DevicesChanged` from it.
- Map a peer to `cloudwind_shelf_core::Device` as follows. `id` is `DeviceId(peer.fingerprint)` and `alias` is `peer.alias`. `device_type` parses `peer.device_type` (lowercase) and defaults to Desktop. `model` is `peer.device_model`, `online` is `peer.online`, and `trusted` comes from the settings' trusted fingerprints.

### Subnet scan

`Sender::scan_now()` is opt-in and non-blocking. It returns `false` while a scan is already running. It sends `POST /api/localsend/v2/register` with our device info and client certificate to every host of each private or link-local IPv4 network the PC is on. Networks wider than /24 are clamped to the /24 around our address, and at most 4 interfaces are scanned. It uses port 53317 by default, 32 concurrent probes, a 500 ms connect timeout, and a 1.5 s request timeout (`ScanConfig`). The probe accepts any server certificate but records its fingerprint, and it keeps the answer only when the returned `fingerprint` matches the presented certificate. Scanned peers are therefore verified. `ScanConfig::targets` overrides the address list, which tests and manually entered hosts use. `Sender::scan(&config)` is the blocking form and returns how many peers answered.

### Transfers

- `Sender::send(&peer, Vec<OutgoingItem>) -> SendId` or `Sender::send_to(fingerprint, items) -> Option<SendId>`. `OutgoingItem::File { path, name, mime }` reads `path` locally. Only `safe_name(name)` goes to the peer (or the path's file name when `name` is empty), never the directory. Error messages also name only the file. `OutgoingItem::Text(String)` sent alone and no larger than 16 KiB becomes a LocalSend message. It is one entry with `fileType: "text"`, `preview` set to the text, the byte count, and its SHA-256, and the receiver answers 204. Text mixed with files, or longer text, is uploaded as `message.txt` with `text/plain`.
- The flow is as follows. Files are hashed locally (SHA-256 is always sent) while the state is `Pending`. Then `POST /prepare-upload` is sent with our `DeviceInfo` while the state is `AwaitingAccept`. A 204 means done (message delivered). A 200 returns tokens for the accepted files only, and the totals are narrowed to them. Then `POST /upload` runs for each accepted file. At most 2 uploads (`parallel_uploads`) stream in parallel from disk with a fixed `Content-Length` while the state is `Sending`. The result is `Done`.
- Status mapping. 401 becomes `NeedsPin`; call `provide_pin(id, pin)` and the same transfer retries with `?pin=`. A wrong PIN returns to `NeedsPin`, and the transfer fails after `pin_timeout` (5 min). 403 becomes `Rejected`. 409 on the offer becomes `Failed("… is busy with another transfer")`. 429, 413, 400, and 5xx become `Failed` with a readable reason. 409 during upload means the receiver ended the session, and 422 means a file changed while it was being sent.
- `cancel(id)` sets the state to `Cancelled` immediately. If uploads are running, the current request aborts and `POST /cancel?sessionId=…` follows. If the offer is still awaiting acceptance, `POST /cancel` is sent without a session ID. Cloudwind's receiver drops the pending prompt for an authenticated sender. The LocalSend app may ignore that request, in which case its prompt stays until the user answers or it times out.
- `progress(id) -> Option<SendProgress>` mirrors shelf-core's `SendProgress`. Map `NeedsPin` to a UI PIN prompt, or to `AwaitingAccept` while the shelf has no PIN UI. Up to 64 finished transfers stay queryable. `SendId` formats to and parses from a decimal string, so it can be stored in `SendHandle(String)`.
- On TLS, every connection presents our LocalSend certificate as the client certificate, so the phone sees the same fingerprint it discovered. The peer's server certificate must hash to the fingerprint it was discovered with (TOFU pinning). A mismatch fails with "presented a different certificate than the one it was discovered with … Refusing to send" before any data is sent. Sending uses HTTPS only.

### Manual checklist (PC to phone)

Run from the repository root in PowerShell. The example stores its identity in `.\localsend-send-test\`, announces itself as **Cloudwind Shelf**, declines anything sent to it, scans the subnet, and lists the devices it finds.

1. Put the phone on the same private Wi-Fi with LocalSend open and encryption (HTTPS) on. Run `cargo run -p cloudwind-localsend --example send -- C:\path\to\photo.jpg`. If Windows Firewall prompts, allow Private networks. Expect the phone under "Devices", a prompt on the phone, then `Sending` and `Done`. Check that the photo opens on the phone with the original name.
2. For text, run `cargo run -p cloudwind-localsend --example send -- "hello from the PC ✓" --to <phone alias>`. The phone should show it as a message, not a file.
3. Send a file and a text together (`-- photo.jpg "caption"`). The phone should receive the photo and `message.txt`.
4. For rejection, send again and tap Decline on the phone. The example should print `Rejected`.
5. For the PIN, enable "Require PIN" in LocalSend's receive settings and send. The example should print `NeedsPin` and ask for the PIN. A wrong PIN should prompt again, and the right one should deliver.
6. For cancel, send a large video and press Ctrl+C while it reports `Sending`. The phone should show the transfer as cancelled or failed with no partial file kept.
7. For discovery without multicast, run with `--no-scan` once and with the scan once. If only the scan run finds the phone, multicast is blocked (firewall or router). If neither finds it, check that the phone and PC are on the same subnet.
8. Symptoms of AP or client isolation (guest Wi-Fi, some mesh routers, "AP isolation" setting): neither the phone nor the PC sees the other. Multicast and the scan both find nothing, and the phone cannot reach the PC's printed address either. Phone hotspot plus PC usually works. Turning off isolation on the router fixes it.
9. Identity pinning: delete `localsend-send-test\identity.pem` and rerun. The phone should show **Cloudwind Shelf** as a new device (new fingerprint). Reinstalling LocalSend on the phone changes its fingerprint the same way, and the PC simply rediscovers it.
