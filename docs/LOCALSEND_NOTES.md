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
