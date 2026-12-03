use cloudwind_localsend::{
    Decision, IncomingTransfer, OutgoingItem, Peer, PromptPolicy, ReceivePrompt, ReceiveSink,
    ReceivedFile, ReceivedText, Receiver, ReceiverConfig, ScanConfig, SendId, SendProgress,
    SendState, Sender,
};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    net::{Ipv4Addr, SocketAddr, TcpListener},
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

type PromptHandler = Box<dyn Fn(ReceivePrompt) + Send + Sync>;

#[derive(Default)]
struct Sink {
    files: Mutex<Vec<(ReceivedFile, Vec<u8>)>>,
    texts: Mutex<Vec<ReceivedText>>,
    prompts: Mutex<Vec<IncomingTransfer>>,
    prompt: Option<PromptHandler>,
}

impl ReceiveSink for Sink {
    fn on_file(&self, file: ReceivedFile) -> io::Result<()> {
        let bytes = fs::read(&file.temp_path)?;
        self.files.lock().unwrap().push((file, bytes));
        Ok(())
    }

    fn on_text(&self, text: ReceivedText) -> io::Result<()> {
        self.texts.lock().unwrap().push(text);
        Ok(())
    }

    fn on_prompt(&self, prompt: ReceivePrompt) {
        self.prompts.lock().unwrap().push(prompt.transfer.clone());
        match &self.prompt {
            Some(handler) => handler(prompt),
            None => prompt.reply.send(Decision::AcceptAll).unwrap(),
        }
    }
}

struct Node {
    receiver: Receiver,
    sink: Arc<Sink>,
    dir: tempfile::TempDir,
}

impl Node {
    fn start(sink: Sink, policy: PromptPolicy, settings: impl FnOnce(&mut ReceiverConfig)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut config =
            ReceiverConfig::new(dir.path().join("identity.pem"), dir.path().join("staging"));
        config.bind = Ipv4Addr::LOCALHOST;
        config.port = 0;
        config.discovery = None;
        settings(&mut config);
        let sink = Arc::new(sink);
        let receiver = Receiver::start(config, Arc::new(policy), sink.clone()).unwrap();
        Self {
            receiver,
            sink,
            dir,
        }
    }

    fn plain() -> Self {
        Self::start(Sink::default(), PromptPolicy::default(), |_| {})
    }

    fn peer(&self) -> Peer {
        Peer::from_device(self.receiver.addr().ip(), self.receiver.device()).unwrap()
    }

    fn sender(&self) -> Sender {
        self.receiver.sender()
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.dir.path().join("outbox").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    fn staging_is_empty(&self) -> bool {
        fs::read_dir(self.dir.path().join("staging"))
            .unwrap()
            .next()
            .is_none()
    }
}

fn file(path: &Path, name: &str, mime: &str) -> OutgoingItem {
    OutgoingItem::File {
        path: path.to_owned(),
        name: name.into(),
        mime: mime.into(),
    }
}

fn wait_for(
    sender: &Sender,
    id: SendId,
    mut done: impl FnMut(&SendProgress) -> bool,
) -> SendProgress {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let progress = sender.progress(id).unwrap();
        if done(&progress) {
            return progress;
        }
        assert!(
            Instant::now() < deadline,
            "timed out; last progress {progress:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn finish(sender: &Sender, id: SendId) -> SendProgress {
    wait_for(sender, id, |progress| progress.state.is_finished())
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 % 251) as u8).collect()
}

#[test]
fn sends_two_files_and_a_text_with_verified_hashes_and_identity() {
    let pc = Node::plain();
    let phone = Node::plain();
    let big = pattern(300_001);
    let small = b"tiny jpeg".to_vec();
    let a = pc.write("a.bin", &big);
    let b = pc.write("IMG_0001.jpg", &small);
    let sender = pc.sender();
    let id = sender.send(
        &phone.peer(),
        vec![
            file(&a, "", ""),
            file(&b, "C:\\Users\\someone\\photo.jpg", "image/jpeg"),
            OutgoingItem::Text("hello 雲".into()),
        ],
    );
    let progress = finish(&sender, id);
    assert_eq!(progress.state, SendState::Done, "{progress:?}");
    let text_len = "hello 雲".len() as u64;
    let total = big.len() as u64 + small.len() as u64 + text_len;
    assert_eq!(progress.bytes_sent, total);
    assert_eq!(progress.bytes_total, total);
    assert_eq!((progress.items_done, progress.items_total), (3, 3));

    let prompts = phone.sink.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    let offer = &prompts[0];
    assert!(!offer.is_inline_text);
    // The phone authenticated the PC's client certificate.
    assert_eq!(
        offer.sender.authenticated_fingerprint.as_deref(),
        Some(pc.receiver.device().fingerprint.as_str())
    );
    let mut offered: Vec<_> = offer.files.iter().map(|f| f.file_name.as_str()).collect();
    offered.sort();
    assert_eq!(offered, ["a.bin", "message.txt", "photo.jpg"]);
    assert!(offer.files.iter().all(|f| f.sha256.is_some()));

    let mut files = phone.sink.files.lock().unwrap();
    files.sort_by(|x, y| x.0.file_name.cmp(&y.0.file_name));
    let expected: [(&str, &[u8], &str); 3] = [
        ("a.bin", &big, "application/octet-stream"),
        ("message.txt", "hello 雲".as_bytes(), "text/plain"),
        ("photo.jpg", &small, "image/jpeg"),
    ];
    assert_eq!(files.len(), 3);
    for ((received, bytes), (name, content, mime)) in files.iter().zip(expected) {
        assert_eq!(received.file_name, name);
        assert_eq!(bytes, content);
        assert_eq!(received.sha256, sha(content));
        assert_eq!(received.mime, mime);
    }
    assert!(phone.sink.texts.lock().unwrap().is_empty());
    assert!(phone.staging_is_empty());
}

#[test]
fn a_lone_short_text_is_delivered_as_a_message_without_upload() {
    let pc = Node::plain();
    let phone = Node::plain();
    let sender = pc.sender();
    let text = "line one\nline two ✓";
    let id = sender.send(&phone.peer(), vec![OutgoingItem::Text(text.into())]);
    let progress = finish(&sender, id);
    assert_eq!(progress.state, SendState::Done);
    assert_eq!((progress.items_done, progress.items_total), (1, 1));
    assert!(phone.sink.prompts.lock().unwrap()[0].is_inline_text);
    let texts = phone.sink.texts.lock().unwrap();
    assert_eq!(texts.len(), 1);
    assert_eq!(texts[0].text, text);
    assert!(phone.sink.files.lock().unwrap().is_empty());
}

#[test]
fn rejection_is_reported() {
    let pc = Node::plain();
    let phone = Node::start(
        Sink {
            prompt: Some(Box::new(|prompt| {
                prompt.reply.send(Decision::Reject).unwrap()
            })),
            ..Sink::default()
        },
        PromptPolicy::default(),
        |_| {},
    );
    let path = pc.write("x.txt", b"x");
    let sender = pc.sender();
    let id = sender.send(&phone.peer(), vec![file(&path, "x.txt", "text/plain")]);
    assert_eq!(finish(&sender, id).state, SendState::Rejected);
    assert!(phone.sink.files.lock().unwrap().is_empty());
}

#[test]
fn pin_required_then_wrong_then_correct_pin() {
    let pc = Node::plain();
    let phone = Node::start(
        Sink::default(),
        PromptPolicy::new([], Some("1234".into())),
        |_| {},
    );
    let path = pc.write("x.bin", b"pinned");
    let sender = pc.sender();
    let id = sender.send(&phone.peer(), vec![file(&path, "x.bin", "")]);
    wait_for(&sender, id, |p| p.state == SendState::NeedsPin);
    assert!(phone.sink.prompts.lock().unwrap().is_empty());
    assert!(sender.provide_pin(id, "0000"));
    // The wrong PIN leads back to NeedsPin; a queued correct PIN is then used.
    wait_for(&sender, id, |_| sender.provide_pin(id, "1234"));
    let progress = finish(&sender, id);
    assert_eq!(progress.state, SendState::Done, "{progress:?}");
    assert_eq!(phone.sink.files.lock().unwrap()[0].1, b"pinned");
    assert!(!sender.provide_pin(id, "1234"));
}

#[test]
fn busy_receiver_and_cancel_while_awaiting_acceptance() {
    let (queued, prompts) = mpsc::channel::<ReceivePrompt>();
    let queued = Mutex::new(queued);
    let pc = Node::plain();
    let phone = Node::start(
        Sink {
            prompt: Some(Box::new(move |prompt| {
                queued.lock().unwrap().send(prompt).unwrap()
            })),
            ..Sink::default()
        },
        PromptPolicy::default(),
        |config| config.prompt_timeout = Duration::from_secs(10),
    );
    let path = pc.write("x.bin", b"abc");
    let sender = pc.sender();
    let first = sender.send(&phone.peer(), vec![file(&path, "x.bin", "")]);
    let _held = prompts.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        sender.progress(first).unwrap().state,
        SendState::AwaitingAccept
    );

    let second = sender.send(&phone.peer(), vec![file(&path, "x.bin", "")]);
    match finish(&sender, second).state {
        SendState::Failed(message) => assert!(message.contains("busy"), "{message}"),
        other => panic!("expected busy failure, got {other:?}"),
    }

    assert!(sender.cancel(first));
    assert_eq!(sender.progress(first).unwrap().state, SendState::Cancelled);
    assert!(!sender.cancel(first));

    // The receiver drops the pending offer (the cancel notice is sent in the background), so a
    // new offer is prompted and can be accepted.
    thread::spawn(move || {
        for prompt in prompts {
            let _ = prompt.reply.send(Decision::AcceptAll);
        }
    });
    assert_eq!(send_when_free(&sender, &phone, &path), SendState::Done);
    assert_eq!(phone.sink.files.lock().unwrap().len(), 1);
}

/// Retry while the receiver still reports the previous session as busy.
fn send_when_free(sender: &Sender, phone: &Node, path: &Path) -> SendState {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let id = sender.send(&phone.peer(), vec![file(path, "", "")]);
        match finish(sender, id).state {
            SendState::Failed(message) if message.contains("busy") => {
                assert!(Instant::now() < deadline, "receiver stayed busy");
                thread::sleep(Duration::from_millis(50));
            }
            state => return state,
        }
    }
}

#[test]
fn cancel_mid_upload_stops_and_frees_the_receiver() {
    let pc = Node::start(Sink::default(), PromptPolicy::default(), |config| {
        config.sender.upload_chunk_delay = Duration::from_millis(2);
        config.sender.parallel_uploads = 1;
    });
    let phone = Node::plain();
    let path = pc.write("large.bin", &pattern(16 * 1024 * 1024));
    let sender = pc.sender();
    let id = sender.send(&phone.peer(), vec![file(&path, "large.bin", "")]);
    let progress = wait_for(&sender, id, |p| {
        p.state == SendState::Sending && p.bytes_sent > 0 || p.state.is_finished()
    });
    assert_eq!(progress.state, SendState::Sending);
    assert!(sender.cancel(id));
    assert_eq!(sender.progress(id).unwrap().state, SendState::Cancelled);
    let sent_at_cancel = sender.progress(id).unwrap().bytes_sent;
    assert!(sent_at_cancel < progress.bytes_total);

    // The receiver session is cancelled, so the next transfer is accepted.
    let small = pc.write("small.bin", b"after");
    assert_eq!(send_when_free(&sender, &phone, &small), SendState::Done);
    let files = phone.sink.files.lock().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].0.file_name, "small.bin");
    drop(files);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !phone.staging_is_empty() {
        assert!(Instant::now() < deadline, "partial upload left behind");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn refuses_a_peer_whose_certificate_does_not_match_the_discovered_fingerprint() {
    let pc = Node::plain();
    let phone = Node::plain();
    let mut impostor = phone.peer();
    impostor.fingerprint = "AB".repeat(32);
    let path = pc.write("secret.txt", b"secret");
    let sender = pc.sender();
    let id = sender.send(&impostor, vec![file(&path, "secret.txt", "text/plain")]);
    match finish(&sender, id).state {
        SendState::Failed(message) => {
            assert!(message.contains("different certificate"), "{message}");
            assert!(!message.contains("outbox"), "leaks local path: {message}");
        }
        other => panic!("expected failure, got {other:?}"),
    }
    assert!(phone.sink.prompts.lock().unwrap().is_empty());
}

#[test]
fn missing_file_fails_without_contacting_the_peer() {
    let pc = Node::plain();
    let phone = Node::plain();
    let sender = pc.sender();
    let missing = pc.dir.path().join("private").join("gone.jpg");
    let id = sender.send(&phone.peer(), vec![file(&missing, "", "image/jpeg")]);
    match finish(&sender, id).state {
        SendState::Failed(message) => {
            assert!(message.contains("gone.jpg"));
            assert!(!message.contains("private"), "leaks local path: {message}");
        }
        other => panic!("expected failure, got {other:?}"),
    }
    assert!(phone.sink.prompts.lock().unwrap().is_empty());
}

#[test]
fn subnet_scan_finds_peers_ignores_self_and_registers_both_ways() {
    let pc = Node::plain();
    let phone = Node::plain();
    let closed: SocketAddr = {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.local_addr().unwrap()
    };
    let sender = pc.sender();
    let changes = sender.subscribe();
    let found = sender.scan(&ScanConfig {
        targets: Some(vec![closed, pc.receiver.addr(), phone.receiver.addr()]),
        connect_timeout: Duration::from_millis(300),
        ..ScanConfig::default()
    });
    assert_eq!(found, 1);
    assert!(changes.try_iter().count() >= 1);
    let peers = sender.peers();
    assert_eq!(peers.len(), 1);
    let peer = &peers[0];
    assert_eq!(peer.fingerprint, phone.receiver.device().fingerprint);
    assert_eq!(peer.addr, phone.receiver.addr());
    assert_eq!(peer.alias, "Cloudwind Shelf");
    assert_eq!(peer.device_type.as_deref(), Some("desktop"));
    assert!(peer.verified && peer.online);

    // The phone learned about the PC from the authenticated /register call.
    let known = phone
        .receiver
        .peers()
        .get(&pc.receiver.device().fingerprint)
        .unwrap();
    assert!(known.verified);
    assert_eq!(known.addr, pc.receiver.addr());

    let path = pc.write("hello.txt", b"hi");
    let id = sender
        .send_to(
            &peer.fingerprint.to_lowercase(),
            vec![file(&path, "", "text/plain")],
        )
        .unwrap();
    assert_eq!(finish(&sender, id).state, SendState::Done);
    assert!(sender.send_to(&"0".repeat(64), Vec::new()).is_none());
}

#[test]
fn scan_now_runs_in_the_background_once_at_a_time() {
    let phone = Node::plain();
    let pc = Node::start(Sink::default(), PromptPolicy::default(), |config| {
        config.sender.scan.targets = Some(vec![phone.receiver.addr()]);
    });
    let sender = pc.sender();
    let changes = sender.subscribe();
    assert!(sender.scan_now());
    changes.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(sender.peers().len(), 1);
}
