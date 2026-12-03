//! Send files or text to a LocalSend device on the LAN.
//!
//! ```text
//! cargo run -p cloudwind-localsend --example send -- <file-or-text>... [--to <alias>] [--wait <secs>] [--no-scan]
//! ```
//!
//! Each argument that names an existing file is sent as a file; anything else is sent as text.

use cloudwind_localsend::{
    Decision, OutgoingItem, PeerInfo, PromptPolicy, ReceivePrompt, ReceiveSink, ReceivedFile,
    ReceivedText, Receiver, ReceiverConfig, SendState,
};
use std::{
    env, io,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

/// Discovery only: this example declines anything sent to it.
struct DeclineSink;

impl ReceiveSink for DeclineSink {
    fn on_file(&self, _: ReceivedFile) -> io::Result<()> {
        Err(io::Error::other("not receiving"))
    }

    fn on_text(&self, _: ReceivedText) -> io::Result<()> {
        Err(io::Error::other("not receiving"))
    }

    fn on_prompt(&self, prompt: ReceivePrompt) {
        let _ = prompt.reply.try_send(Decision::Reject);
    }

    fn on_peer(&self, peer: PeerInfo) {
        println!(
            "  seen {:?} at {} ({})",
            peer.device.alias,
            peer.ip,
            if peer.authenticated_fingerprint.is_some() {
                "verified"
            } else {
                "unverified"
            }
        );
    }
}

fn mime_for(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "zip" => "application/zip",
        "apk" => "application/vnd.android.package-archive",
        _ => "application/octet-stream",
    }
}

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut items = Vec::new();
    let mut to: Option<String> = None;
    let mut wait = Duration::from_secs(4);
    let mut scan = true;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--to" => to = Some(args.next().ok_or("--to needs an alias")?),
            "--wait" => {
                wait = Duration::from_secs(args.next().ok_or("--wait needs seconds")?.parse()?)
            }
            "--no-scan" => scan = false,
            _ if Path::new(&arg).is_file() => {
                let path = PathBuf::from(&arg);
                items.push(OutgoingItem::File {
                    mime: mime_for(&path).into(),
                    name: String::new(),
                    path,
                });
            }
            _ => items.push(OutgoingItem::Text(arg)),
        }
    }
    if items.is_empty() {
        return Err(
            "usage: send <file-or-text>... [--to <alias>] [--wait <secs>] [--no-scan]".into(),
        );
    }

    let state = PathBuf::from("localsend-send-test");
    let config = ReceiverConfig::new(state.join("identity.pem"), state.join("staging"));
    let receiver = Receiver::start(
        config,
        Arc::new(PromptPolicy::default()),
        Arc::new(DeclineSink),
    )?;
    println!(
        "Announced as {:?} on {} ({})",
        receiver.device().alias,
        receiver.addr(),
        receiver.device().fingerprint
    );
    let sender = receiver.sender();
    if scan {
        sender.scan_now();
    }
    println!("Discovering for {}s...", wait.as_secs());
    thread::sleep(wait);

    let peers = sender.peers();
    if peers.is_empty() {
        return Err(
            "No LocalSend devices found. Open LocalSend on the phone (same Wi-Fi), \
                    check Windows Firewall allows Private networks, and retry with --wait 10."
                .into(),
        );
    }
    println!("Devices:");
    for peer in &peers {
        println!(
            "  {:?} {} {} at {} {}",
            peer.alias,
            peer.device_type.as_deref().unwrap_or("?"),
            peer.device_model.as_deref().unwrap_or(""),
            peer.addr,
            if peer.verified { "(verified)" } else { "" }
        );
    }
    let peer = match &to {
        Some(alias) => peers
            .iter()
            .find(|peer| peer.alias.eq_ignore_ascii_case(alias))
            .or_else(|| {
                peers
                    .iter()
                    .find(|peer| peer.alias.to_lowercase().contains(&alias.to_lowercase()))
            })
            .ok_or_else(|| format!("No device named {alias:?}"))?,
        None if peers.len() == 1 => &peers[0],
        None => return Err("Several devices found; pick one with --to <alias>".into()),
    };

    println!("Sending to {:?} ({})", peer.alias, peer.fingerprint);
    let started = Instant::now();
    let id = sender.send(peer, items);
    let mut last = None;
    loop {
        let progress = sender.progress(id).ok_or("transfer vanished")?;
        if last.as_ref() != Some(&progress) {
            println!(
                "  {:?}: {}/{} bytes, {}/{} items",
                progress.state,
                progress.bytes_sent,
                progress.bytes_total,
                progress.items_done,
                progress.items_total
            );
            if progress.state == SendState::NeedsPin {
                println!("Enter the PIN shown on {:?}:", peer.alias);
                let mut pin = String::new();
                io::stdin().read_line(&mut pin)?;
                sender.provide_pin(id, pin.trim());
            }
        }
        if progress.state.is_finished() {
            println!("Finished in {:.1}s", started.elapsed().as_secs_f32());
            return match progress.state {
                SendState::Done => Ok(()),
                other => Err(format!("{other:?}").into()),
            };
        }
        last = Some(progress);
        thread::sleep(Duration::from_millis(200));
    }
}
