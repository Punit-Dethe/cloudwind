#![allow(clippy::result_large_err)] // Test helpers preserve ureq's HTTP status and response.

use cloudwind_localsend::{
    Decision, IncomingTransfer, PeerInfo, PromptPolicy, ReceivePrompt, ReceiveSink, ReceivedFile,
    ReceivedText, Receiver, ReceiverConfig, DEFAULT_PORT,
};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, ServerName},
    ClientConfig, ClientConnection, RootCertStore, StreamOwned,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::Duration,
};

const API: &str = "/api/localsend/v2";

type UreqResult = Result<ureq::Response, ureq::Error>;
type PromptHandler = Box<dyn Fn(ReceivePrompt) + Send + Sync>;

#[derive(Default)]
struct Sink {
    files: Mutex<Vec<(ReceivedFile, Vec<u8>)>>,
    texts: Mutex<Vec<ReceivedText>>,
    peers: Mutex<Vec<PeerInfo>>,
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

    fn on_peer(&self, peer: PeerInfo) {
        self.peers.lock().unwrap().push(peer);
    }
}

struct TestReceiver {
    receiver: Receiver,
    dir: tempfile::TempDir,
    sink: Arc<Sink>,
    client: Client,
}

impl TestReceiver {
    fn start() -> Self {
        Self::with(Sink::default(), PromptPolicy::default(), |_| {})
    }

    fn with(sink: Sink, policy: PromptPolicy, settings: impl FnOnce(&mut ReceiverConfig)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(dir.path());
        settings(&mut config);
        let sink = Arc::new(sink);
        let receiver = Receiver::start(config, Arc::new(policy), sink.clone()).unwrap();
        let client = Client::new(&receiver, None);
        Self {
            receiver,
            dir,
            sink,
            client,
        }
    }

    fn staging_is_empty(&self) -> bool {
        fs::read_dir(self.dir.path().join("staging"))
            .unwrap()
            .next()
            .is_none()
    }
}

fn config(dir: &std::path::Path) -> ReceiverConfig {
    let mut config = ReceiverConfig::new(dir.join("identity.pem"), dir.join("staging"));
    config.bind = Ipv4Addr::LOCALHOST;
    config.port = 0;
    config.discovery = None;
    config
}

struct Client {
    agent: ureq::Agent,
    tls: Arc<ClientConfig>,
    addr: SocketAddr,
    info: Value,
}

impl Client {
    fn new(receiver: &Receiver, certificate: Option<&rcgen::CertifiedKey<rcgen::KeyPair>>) -> Self {
        let addr = receiver.addr();
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(receiver.certificate_der().to_vec()))
            .unwrap();
        let builder =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots);
        let (tls, fingerprint) = match certificate {
            Some(certificate) => (
                builder
                    .with_client_auth_cert(
                        vec![certificate.cert.der().clone()],
                        PrivateKeyDer::try_from(certificate.signing_key.serialize_der()).unwrap(),
                    )
                    .unwrap(),
                sha(certificate.cert.der().as_ref()).to_ascii_uppercase(),
            ),
            None => (
                builder.with_no_client_auth(),
                "unverified-test-device".into(),
            ),
        };
        let tls = Arc::new(tls);
        let agent = ureq::AgentBuilder::new()
            .try_proxy_from_env(false)
            .resolver(move |_: &str| Ok(vec![addr]))
            .tls_config(tls.clone())
            .timeout(Duration::from_secs(4))
            .build();
        let info = json!({
            "alias": "Test phone", "version": "2.2", "deviceType": "mobile",
            "port": DEFAULT_PORT, "protocol": "https", "fingerprint": fingerprint,
            "download": false, "futureField": {"value": 1}
        });
        Self {
            agent,
            tls,
            addr,
            info,
        }
    }

    fn request(&self, method: &str, path: &str) -> ureq::Request {
        self.agent.request(
            method,
            &format!("https://cloudwind.local:{}{path}", self.addr.port()),
        )
    }

    fn prepare(&self, files: Value) -> UreqResult {
        self.prepare_at("", files)
    }

    fn prepare_at(&self, query: &str, files: Value) -> UreqResult {
        post_json(
            self.request("POST", &format!("{API}/prepare-upload{query}")),
            &json!({"info": self.info, "files": files, "extension": true}),
        )
    }

    fn upload(&self, prepared: &Value, id: &str, bytes: &[u8]) -> UreqResult {
        self.request(
            "POST",
            &upload_path(prepared, id, prepared["files"][id].as_str().unwrap()),
        )
        .send_bytes(bytes)
    }

    fn cancel(&self, prepared: &Value) -> UreqResult {
        self.request(
            "POST",
            &format!(
                "{API}/cancel?sessionId={}",
                prepared["sessionId"].as_str().unwrap()
            ),
        )
        .send_bytes(&[])
    }

    fn connect(&self) -> StreamOwned<ClientConnection, TcpStream> {
        let socket = TcpStream::connect(self.addr).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let connection = ClientConnection::new(
            self.tls.clone(),
            ServerName::try_from("cloudwind.local").unwrap(),
        )
        .unwrap();
        StreamOwned::new(connection, socket)
    }
}

fn post_json(request: ureq::Request, value: &Value) -> UreqResult {
    request
        .set("Content-Type", "application/json")
        .send_bytes(&serde_json::to_vec(value).unwrap())
}

fn upload_path(prepared: &Value, id: &str, token: &str) -> String {
    let session = prepared["sessionId"].as_str().unwrap();
    let query: String = form_urlencoded::Serializer::new(String::new())
        .append_pair("sessionId", session)
        .append_pair("fileId", id)
        .append_pair("token", token)
        .finish();
    format!("{API}/upload?{query}")
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn status(result: UreqResult) -> u16 {
    match result {
        Ok(response) => response.status(),
        Err(ureq::Error::Status(status, _)) => status,
        Err(err) => panic!("unexpected transport error: {err}"),
    }
}

fn response_json(result: UreqResult) -> Value {
    let response = result.unwrap();
    assert_eq!(response.status(), 200);
    serde_json::from_reader(response.into_reader()).unwrap()
}

fn file(id: &str, name: &str, size: usize) -> Value {
    json!({"id": id, "fileName": name, "size": size, "fileType": "image/jpeg", "metadata": {"modified": null}})
}

#[test]
fn info_register_and_https_port_fallback_use_the_persisted_identity() {
    let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = occupied.local_addr().unwrap().port();
    let receiver = TestReceiver::with(Sink::default(), PromptPolicy::default(), |config| {
        config.port = port
    });
    assert_ne!(receiver.receiver.addr().port(), port);
    assert_eq!(
        receiver.receiver.device().port,
        Some(receiver.receiver.addr().port())
    );
    let info = response_json(
        receiver
            .client
            .request("GET", &format!("{API}/info"))
            .call(),
    );
    let fingerprint = sha(receiver.receiver.certificate_der()).to_ascii_uppercase();
    assert_eq!(info["fingerprint"], fingerprint);
    assert_eq!(info["version"], "2.2");
    assert_eq!(info["download"], false);
    assert!(info.get("port").is_none());

    let register = response_json(post_json(
        receiver.client.request("POST", &format!("{API}/register")),
        &receiver.client.info,
    ));
    assert_eq!(register, info);
    assert_eq!(
        receiver.sink.peers.lock().unwrap()[0].device.alias,
        "Test phone"
    );
    assert_eq!(
        status(receiver.client.request("GET", "/api/status").call()),
        404
    );
    assert_eq!(
        status(receiver.client.request("GET", "/lan/v1/hello").call()),
        404
    );

    let second = Receiver::start(
        config(receiver.dir.path()),
        Arc::new(PromptPolicy::default()),
        receiver.sink.clone(),
    )
    .unwrap();
    assert_eq!(second.device().fingerprint, fingerprint);
}

#[test]
fn uploads_two_files_concurrently_and_computes_both_hashes() {
    let env = TestReceiver::start();
    let contents = [vec![1; 100_001], b"some more bytes".to_vec()];
    let mut first = file("a", "one.jpg", contents[0].len());
    first["sha256"] = json!(sha(&contents[0]).to_ascii_uppercase());
    let other = "b with +/symbols";
    let tokens = response_json(env.client.prepare(json!({
        "a": first, (other): file(other, "two.jpg", contents[1].len())
    })));
    assert_ne!(tokens["files"]["a"], tokens["files"][other]);
    assert_eq!(status(env.client.prepare(json!({"a": first}))), 409);
    let bad = upload_path(&tokens, "a", "wrong-token");
    assert_eq!(
        status(env.client.request("POST", &bad).send_bytes(&contents[0])),
        403
    );
    thread::scope(|scope| {
        let first = scope.spawn(|| status(env.client.upload(&tokens, "a", &contents[0])));
        let second = scope.spawn(|| status(env.client.upload(&tokens, other, &contents[1])));
        assert_eq!(first.join().unwrap(), 200);
        assert_eq!(second.join().unwrap(), 200);
    });
    assert_eq!(status(env.client.upload(&tokens, "a", &contents[0])), 409);
    let mut stored = env.sink.files.lock().unwrap();
    stored.sort_by(|a, b| a.0.file_name.cmp(&b.0.file_name));
    for ((item, bytes), expected) in stored.iter().zip(contents) {
        assert_eq!(bytes, &expected);
        assert_eq!(item.sha256, sha(&expected));
        assert_eq!(item.mime, "image/jpeg");
        assert!(!item.temp_path.exists());
    }
    assert_eq!(stored.len(), 2);
    assert!(env.staging_is_empty());
}

#[test]
fn checksum_mismatch_discards_bytes_and_token_can_retry_or_cancel() {
    let env = TestReceiver::start();
    let mut metadata = file("a", "one.jpg", 3);
    metadata["sha256"] = json!(sha(b"abc"));
    let tokens = response_json(env.client.prepare(json!({"a": metadata})));
    assert_eq!(status(env.client.upload(&tokens, "a", b"bad")), 422);
    assert!(env.sink.files.lock().unwrap().is_empty());
    assert!(env.staging_is_empty());
    assert_eq!(status(env.client.upload(&tokens, "a", b"abc")), 200);
    let next = response_json(env.client.prepare(json!({"a": metadata})));
    assert_ne!(tokens["sessionId"], next["sessionId"]);
    assert_eq!(status(env.client.cancel(&next)), 200);
    assert_eq!(status(env.client.upload(&next, "a", b"abc")), 409);
    assert!(env.staging_is_empty());
}

#[test]
fn partial_acceptance_returns_only_selected_tokens_and_flattened_names() {
    let sink = Sink {
        prompt: Some(Box::new(|prompt| {
            prompt
                .reply
                .send(Decision::AcceptOnly(
                    ["a", "b", "c", "d", "e"].map(str::to_owned).into(),
                ))
                .unwrap();
        })),
        ..Sink::default()
    };
    let env = TestReceiver::with(sink, PromptPolicy::default(), |_| {});
    let files = [
        ("a", "../x", "x"),
        ("b", "C:\\y", "y"),
        ("c", "..\\z", "z"),
        ("d", "my\u{0000}f<\">:*?|.jpg", "my_f_______.jpg"),
        ("e", "CON.txt", "_CON.txt"),
        ("skip", "ignored.jpg", "ignored.jpg"),
    ];
    let offered: serde_json::Map<_, _> = files
        .iter()
        .map(|(id, input, _)| (id.to_string(), file(id, input, 1)))
        .collect();
    let tokens = response_json(env.client.prepare(Value::Object(offered)));
    assert_eq!(tokens["files"].as_object().unwrap().len(), 5);
    assert!(tokens["files"].get("skip").is_none());
    for (id, _, _) in files.into_iter().take(5) {
        assert_eq!(status(env.client.upload(&tokens, id, b"x")), 200);
    }
    let stored = env.sink.files.lock().unwrap();
    for ((item, _), (_, _, expected)) in stored.iter().zip(files) {
        assert_eq!(item.file_name, expected);
    }
    assert_eq!(stored.len(), 5);
    assert!(env.staging_is_empty());
}

#[test]
fn rejects_explicitly_or_after_prompt_timeout_and_enforces_pin_rate_limit() {
    let (queued, prompts) = mpsc::channel();
    let sink = Sink {
        prompt: Some(Box::new(move |prompt| queued.send(prompt).unwrap())),
        ..Sink::default()
    };
    let env = TestReceiver::with(sink, PromptPolicy::new([], Some("1234".into())), |config| {
        config.prompt_timeout = Duration::from_millis(350);
    });
    let offer = json!({"a": file("a", "x.jpg", 1)});
    assert_eq!(status(env.client.prepare(offer.clone())), 401);
    assert!(env.sink.prompts.lock().unwrap().is_empty());
    thread::scope(|scope| {
        let attempt = scope.spawn(|| status(env.client.prepare_at("?pin=1234", offer.clone())));
        let prompt = prompts.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            status(env.client.prepare_at("?pin=1234", offer.clone())),
            409
        );
        prompt.reply.send(Decision::Reject).unwrap();
        assert_eq!(attempt.join().unwrap(), 403);
    });
    assert_eq!(
        status(env.client.prepare_at("?pin=1234", offer.clone())),
        403
    );
    let expired = prompts.try_recv().unwrap();
    assert!(expired.reply.send(Decision::AcceptAll).is_err());
    for _ in 0..7 {
        assert_eq!(
            status(env.client.prepare_at("?pin=4321", offer.clone())),
            401
        );
    }
    assert_eq!(
        status(env.client.prepare_at("?pin=4321", offer.clone())),
        429
    );
    assert_eq!(status(env.client.prepare_at("?pin=1234", offer)), 429);
}

#[test]
fn trusted_fingerprint_requires_client_certificate_and_binds_the_session() {
    let identity = rcgen::generate_simple_self_signed(vec!["phone.local".into()]).unwrap();
    let fingerprint = sha(identity.cert.der().as_ref());
    let env = TestReceiver::with(
        Sink {
            prompt: Some(Box::new(|prompt| {
                prompt.reply.send(Decision::Reject).unwrap()
            })),
            ..Sink::default()
        },
        PromptPolicy::new([fingerprint.clone()], None),
        |_| {},
    );
    let mut spoofed = Client::new(&env.receiver, None);
    spoofed.info["fingerprint"] = json!(fingerprint);
    let offer = json!({"a": file("a", "x.jpg", 1)});
    assert_eq!(status(spoofed.prepare(offer.clone())), 403);
    let mut sender = Client::new(&env.receiver, Some(&identity));
    let trusted_info = sender.info.clone();
    sender.info["fingerprint"] = json!("mismatch");
    assert_eq!(status(sender.prepare(offer.clone())), 403);
    sender.info = trusted_info;
    let tokens = response_json(sender.prepare(offer));
    assert_eq!(env.sink.prompts.lock().unwrap().len(), 1);
    assert_eq!(status(spoofed.upload(&tokens, "a", b"A")), 403);
    assert_eq!(status(spoofed.cancel(&tokens)), 403);
    assert_eq!(status(sender.upload(&tokens, "a", b"A")), 200);
}

#[test]
fn single_text_preview_uses_204_and_plain_text_files_still_upload() {
    let env = TestReceiver::start();
    let text = "hello 雲\nsecond line";
    for kind in ["text", "text/plain; charset=utf-8"] {
        let metadata = json!({
            "id":"a", "fileName":"message.txt", "fileType":kind, "size":text.len(),
            "preview":text, "sha256":sha(text.as_bytes())
        });
        let response = env.client.prepare(json!({"a": metadata})).unwrap();
        assert_eq!(response.status(), 204);
        assert!(response.header("Content-Length").is_none());
        assert!(
            env.sink
                .prompts
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .is_inline_text
        );
    }
    let metadata = json!({"id":"a","fileName":"ordinary.txt","fileType":"text","size":3});
    let tokens = response_json(env.client.prepare(json!({"a": metadata})));
    assert_eq!(status(env.client.upload(&tokens, "a", b"txt")), 200);
    assert_eq!(env.sink.files.lock().unwrap()[0].0.mime, "text/plain");
    let texts = env.sink.texts.lock().unwrap();
    assert_eq!(texts.len(), 2);
    assert!(texts
        .iter()
        .all(|received| received.text == text && received.sha256 == sha(text.as_bytes())));
}

#[test]
fn chunked_upload_and_expect_continue_are_supported() {
    let env = TestReceiver::start();
    let prepared = response_json(env.client.prepare(json!({"a": file("a", "test", 3)})));
    let path = upload_path(&prepared, "a", prepared["files"]["a"].as_str().unwrap());
    let mut conn = BufReader::new(env.client.connect());
    write!(conn.get_mut(), "POST {path} HTTP/1.1\r\nHost: cloudwind.local\r\nTransfer-Encoding: chunked\r\nExpect: 100-continue\r\n\r\n").unwrap();
    conn.get_mut().flush().unwrap();
    let mut status = String::new();
    conn.read_line(&mut status).unwrap();
    assert!(status.starts_with("HTTP/1.1 100 "));
    let mut blank = [0; 2];
    conn.read_exact(&mut blank).unwrap();
    assert_eq!(&blank, b"\r\n");
    conn.get_mut()
        .write_all(b"1\r\na\r\n2\r\nbc\r\n0\r\n\r\n")
        .unwrap();
    conn.get_mut().flush().unwrap();
    status.clear();
    conn.read_line(&mut status).unwrap();
    assert!(status.starts_with("HTTP/1.1 200 "));
    assert_eq!(env.sink.files.lock().unwrap()[0].1, b"abc");
}

#[test]
fn cancel_during_upload_releases_the_slot_without_delivering_partial_bytes() {
    let env = TestReceiver::start();
    let offer = json!({"a": file("a", "test", 3)});
    let prepared = response_json(env.client.prepare(offer.clone()));
    let path = upload_path(&prepared, "a", prepared["files"]["a"].as_str().unwrap());
    let mut conn = BufReader::new(env.client.connect());
    write!(conn.get_mut(), "POST {path} HTTP/1.1\r\nHost: cloudwind.local\r\nContent-Length: 3\r\nExpect: 100-continue\r\n\r\n").unwrap();
    conn.get_mut().flush().unwrap();
    let mut line = String::new();
    conn.read_line(&mut line).unwrap();
    assert!(line.starts_with("HTTP/1.1 100 "));
    let mut blank = [0; 2];
    conn.read_exact(&mut blank).unwrap();
    conn.get_mut().write_all(b"a").unwrap();
    conn.get_mut().flush().unwrap();
    assert_eq!(status(env.client.cancel(&prepared)), 200);
    let new_session = response_json(env.client.prepare(offer));
    conn.get_mut().write_all(b"bc").unwrap();
    conn.get_mut().flush().unwrap();
    line.clear();
    conn.read_line(&mut line).unwrap();
    assert!(line.starts_with("HTTP/1.1 409 "));
    assert!(env.staging_is_empty());
    assert!(env.sink.files.lock().unwrap().is_empty());
    assert_eq!(status(env.client.upload(&new_session, "a", b"abc")), 200);
}

#[test]
fn enforces_file_count_size_and_total_before_prompting() {
    let env = TestReceiver::with(Sink::default(), PromptPolicy::default(), |config| {
        config.max_files = 2;
        config.max_file_bytes = 4;
        config.max_session_bytes = 6;
    });
    assert_eq!(
        status(env.client.prepare(json!({"a": file("a", "x", 5)}))),
        413
    );
    assert_eq!(
        status(
            env.client
                .prepare(json!({"a": file("a", "x", 4), "b": file("b", "y", 3)}))
        ),
        413
    );
    assert_eq!(
        status(env.client.prepare(
            json!({"a": file("a", "x", 1), "b": file("b", "y", 1), "c": file("c", "z", 1)})
        )),
        413
    );
    assert!(env.sink.prompts.lock().unwrap().is_empty());
}
