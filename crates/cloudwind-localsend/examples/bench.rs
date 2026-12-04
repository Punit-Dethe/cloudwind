//! Throughput benchmark: this crate's LocalSend sender uploading a folder of files into this
//! crate's LocalSend receiver, both in one process, over loopback or a LAN address of this PC.
//! Used for docs/LAN_SPEED.md (the yardstick Cloudwind's own direct link is compared against).
//!
//! ```text
//! cargo run --release -p cloudwind-localsend --example bench -- <folder> [--ip 127.0.0.1] [--port 53390] [--parallel 2]
//! ```
//!
//! Received files are moved into `<folder>-received/` (a rename, like the Shelf's sink) and then
//! deleted, so the run costs no extra disk space.

use cloudwind_localsend::{
    Decision, OutgoingItem, Peer, PeerInfo, PromptPolicy, ReceivePrompt, ReceiveSink, ReceivedFile,
    ReceivedText, Receiver, ReceiverConfig, SendState,
};
use std::{
    env, fs, io,
    net::{IpAddr, Ipv4Addr},
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

struct MoveSink(PathBuf);

impl ReceiveSink for MoveSink {
    fn on_file(&self, file: ReceivedFile) -> io::Result<()> {
        let target = self.0.join(&file.file_name);
        fs::rename(&file.temp_path, &target)?;
        fs::remove_file(target)
    }
    fn on_text(&self, _: ReceivedText) -> io::Result<()> {
        Ok(())
    }
    fn on_prompt(&self, prompt: ReceivePrompt) {
        let _ = prompt.reply.try_send(Decision::AcceptAll);
    }
    fn on_peer(&self, _: PeerInfo) {}
}

struct NoSink;
impl ReceiveSink for NoSink {
    fn on_file(&self, _: ReceivedFile) -> io::Result<()> {
        Err(io::Error::other("not receiving"))
    }
    fn on_text(&self, _: ReceivedText) -> io::Result<()> {
        Ok(())
    }
    fn on_prompt(&self, prompt: ReceivePrompt) {
        let _ = prompt.reply.try_send(Decision::Reject);
    }
    fn on_peer(&self, _: PeerInfo) {}
}

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut args = env::args().skip(1);
    let folder = PathBuf::from(args.next().ok_or("usage: bench <folder> [--ip a.b.c.d] [--port n] [--parallel n]")?);
    let (mut ip, mut port, mut parallel) = (Ipv4Addr::LOCALHOST, 53390u16, 2usize);
    while let Some(a) = args.next() {
        let v = args.next().ok_or("missing value")?;
        match a.as_str() {
            "--ip" => ip = v.parse()?,
            "--port" => port = v.parse()?,
            "--parallel" => parallel = v.parse()?,
            _ => return Err(format!("unknown {a}").into()),
        }
    }
    let mut files: Vec<PathBuf> = fs::read_dir(&folder)?.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_file()).collect();
    files.sort();
    let total: u64 = files.iter().map(|p| fs::metadata(p).map(|m| m.len()).unwrap_or(0)).sum();

    let tmp = tempfile::tempdir()?;
    let out = PathBuf::from(format!("{}-received", folder.display()));
    fs::create_dir_all(&out)?;

    let mut rc = ReceiverConfig::new(tmp.path().join("r/identity.pem"), folder.parent().unwrap().join(".ls-staging"));
    rc.bind = Ipv4Addr::UNSPECIFIED;
    rc.port = port;
    rc.discovery = None;
    rc.max_files = 100_000;
    rc.max_session_bytes = 64 << 30;
    let receiver = Receiver::start(rc, Arc::new(PromptPolicy::new([], None)), Arc::new(MoveSink(out.clone())))?;

    let mut sc = ReceiverConfig::new(tmp.path().join("s/identity.pem"), tmp.path().join("s/staging"));
    sc.bind = Ipv4Addr::LOCALHOST;
    sc.port = port + 1;
    sc.discovery = None;
    sc.sender.parallel_uploads = parallel;
    let sending = Receiver::start(sc, Arc::new(PromptPolicy::default()), Arc::new(NoSink))?;
    let sender = sending.sender();

    let peer = Peer::from_device(IpAddr::V4(ip), receiver.device()).ok_or("receiver advertises no https port")?;
    let items = files
        .iter()
        .map(|p| OutgoingItem::File { path: p.clone(), name: String::new(), mime: "application/octet-stream".into() })
        .collect();
    let started = Instant::now();
    let id = sender.send(&peer, items);
    loop {
        let p = sender.progress(id).ok_or("transfer vanished")?;
        if p.state.is_finished() {
            let secs = started.elapsed().as_secs_f64();
            if p.state != SendState::Done {
                return Err(format!("{:?}", p.state).into());
            }
            println!(
                "localsend {} files {:.1} MB in {:.3}s = {:.1} MB/s, {:.2} ms/file (parallel {parallel}, {ip})",
                files.len(),
                total as f64 / 1e6,
                secs,
                total as f64 / 1e6 / secs,
                secs * 1000.0 / files.len() as f64
            );
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    let _ = fs::remove_dir_all(&out);
    Ok(())
}
