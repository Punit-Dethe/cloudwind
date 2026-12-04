use super::*;
use crate::{
    outbox::{self, Outbox, PHONE_ID},
    shelf_runtime::{LogShelfUi, ShelfRuntime},
    web,
};
use cloudwind_shelf_core::{DeviceId, Lane, NewItem, Origin, SendState, ShelfApi, ShelfError};
use serde_json::{json, Value};
use std::thread;

#[test]
fn outbox_wait_defaults_and_clamps() {
    for (query, seconds) in [
        ("", 0),
        ("wait=invalid", 0),
        ("wait=-2", 0),
        ("wait=7", 7),
        ("wait=26", 25),
        ("wait=99999999999999999999999999999", 25),
    ] {
        assert_eq!(outbox_wait(query), Duration::from_secs(seconds));
    }
}

/// Real pinned HTTPS and the production LAN, dashboard and Shelf runtimes, isolated from the
/// desktop hotkey, LocalSend discovery, and the user's config.
#[test]
fn phone_outbox_over_pinned_tls() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    let key = LibraryKey::generate();
    let library = dir.path().join("photos");
    fs::write(
        &config,
        json!({ "key": key.to_base64(), "library": library }).to_string(),
    )
    .unwrap();
    let (cfg, key) = crate::load(&config).unwrap();
    let state_dir = crate::state_dir(&config).unwrap();
    let state = Arc::new(State::load(&state_dir).unwrap());
    let drops = Arc::new(DropStore::load(&state_dir).unwrap());
    let identity = load_or_create_identity(&state_dir).unwrap();
    let (lan_server, addr) = start(&identity, "127.0.0.1", 0).unwrap();
    let web_server = web::start(0).unwrap();
    let dashboard = format!("http://{}", web_server.addr());
    let runtime = Arc::new(Runtime::new(
        Some(config),
        cfg.library.clone(),
        dir.path().join("files"),
        dir.path().join("received"),
        3600,
        addr.port(),
        web_server.addr().port(),
        60,
        true,
        identity.fingerprint.clone(),
        None,
        None,
        dashboard.clone(),
    ));
    let outbox = Arc::new(Outbox::open(&state_dir).unwrap());
    assert!(runtime.outbox.set(outbox.clone()).is_ok());
    let shelf = ShelfRuntime::start(
        &state_dir,
        runtime.clone(),
        drops.clone(),
        Arc::new(LogShelfUi::new(&runtime)),
    )
    .unwrap();
    let api = shelf.api();
    let receiver = Arc::new(
        Lan::new(cfg.library, state.clone(), &key, None).with_outbox(Some(outbox.clone())),
    );
    let lan_thread = {
        let server = lan_server.clone();
        thread::spawn(move || serve(receiver, server))
    };
    let web_thread = {
        let server = web_server.clone();
        let runtime = runtime.clone();
        thread::spawn(move || web::serve(runtime, state, drops, server))
    };

    // Trust only the isolated identity and resolve its certificate name to the loopback listener.
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(pem_to_der(&identity.cert_pem).unwrap().into())
        .unwrap();
    let tls = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let client = ureq::AgentBuilder::new()
        .tls_config(Arc::new(tls))
        .resolver(move |_: &str| Ok(vec![addr]))
        .timeout(Duration::from_secs(10))
        .build();
    let base = format!("https://cloudwind.local:{}/lan/v1", addr.port());
    let auth = format!("Bearer {}", key.lan_auth_token());
    let request = |method: &str, path: &str| {
        client
            .request(method, &format!("{base}{path}"))
            .set("Authorization", &auth)
    };
    let phone = DeviceId(PHONE_ID.into());
    let device_events = api.subscribe_devices();

    for (method, path) in [
        ("GET", "/outbox?wait=25"),
        ("GET", "/outbox/unknown"),
        ("POST", "/outbox/unknown/ack"),
    ] {
        let error = client
            .request(method, &format!("{base}{path}"))
            .call()
            .unwrap_err();
        assert!(matches!(error, ureq::Error::Status(401, _)), "{error}");
    }
    assert!(api.devices().is_empty());
    assert_eq!(outbox.waiters(), 0);
    let text = api
        .store()
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "Hello from Shelf",
            Origin::device("PC"),
            outbox::now_secs(),
        ))
        .unwrap();
    assert!(matches!(
        api.send_to_device(&phone, std::slice::from_ref(&text.id)),
        Err(ShelfError::DeviceNotFound(_))
    ));
    assert!(matches!(
        api.send_to_device(&DeviceId("other".into()), std::slice::from_ref(&text.id)),
        Err(ShelfError::Unsupported(_))
    ));

    assert_eq!(request("GET", "/hello").call().unwrap().status(), 200);
    device_events.recv_timeout(Duration::from_secs(2)).unwrap();
    let devices = api.devices();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].id, phone);
    assert!(devices[0].online);
    assert!(!api.settings().localsend_enabled);
    // Age out the phone without a 90-second wall clock delay. The Shelf still queues to it.
    outbox.record_seen(outbox::now_secs() - 90);
    device_events.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(!api.devices()[0].online);
    assert!(api.devices()[0].can_send());

    let expected: Vec<u8> = (0..150_000).map(|i| (i % 251) as u8).collect();
    let source = dir.path().join("sample.bin");
    fs::write(&source, &expected).unwrap();
    let file = api
        .store()
        .insert(NewItem::from_file(
            Lane::Clipboard,
            source.clone(),
            expected.len() as u64,
            "application/octet-stream",
            None,
            Origin::device("PC"),
            outbox::now_secs(),
        ))
        .unwrap();

    // Exercise the offline route before the phone starts polling.
    let offline = api
        .send_to_device(&phone, std::slice::from_ref(&text.id))
        .unwrap();
    assert_eq!(api.send_progress(&offline).state, SendState::Queued);
    api.cancel_send(&offline).unwrap();
    assert_eq!(api.send_progress(&offline).state, SendState::Cancelled);

    let mut polls = Vec::new();
    for expected_waiters in 1..=2 {
        let req = request("GET", "/outbox?wait=25");
        polls.push(thread::spawn(move || {
            req.call().unwrap().into_json::<Value>().unwrap()
        }));
        let start = Instant::now();
        while outbox.waiters() != expected_waiters {
            assert!(start.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(5));
        }
    }
    // While the two polls are held, the third responds promptly and both backup routes work.
    let start = Instant::now();
    assert_eq!(
        request("GET", "/outbox?wait=25")
            .call()
            .unwrap()
            .into_json::<Value>()
            .unwrap(),
        json!({"v":1,"items":[]})
    );
    let sha = hash_reader(&b"backup"[..]).unwrap().0;
    let plan = request("POST", "/plan")
        .send_json(json!({
            "items": [{"id": "backup", "sha256": sha, "size": 6}]
        }))
        .unwrap()
        .into_json::<Value>()
        .unwrap();
    assert_eq!(
        plan,
        json!({"have":[],"cloud":[],"want":[{"id":"backup","offset":0}]})
    );
    let upload = request(
        "PUT",
        &format!("/file/{sha}?size=6&offset=0&name=backup.jpg"),
    )
    .send_bytes(b"backup")
    .unwrap();
    assert_eq!(upload.status(), 200);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(outbox.waiters(), 2);

    let batch = api
        .send_to_device(&phone, &[file.id, text.id.clone()])
        .unwrap();
    fs::remove_file(source).unwrap();
    let mut results = polls.into_iter().map(|poll| poll.join().unwrap());
    let list = results.next().unwrap();
    assert_eq!(results.next().unwrap(), list);
    let [file, text] = list["items"].as_array().unwrap().as_slice() else {
        panic!("two items expected")
    };
    assert_eq!(file["name"], "sample.bin");
    assert_eq!(text["text"], "Hello from Shelf");
    let file_path = format!("/outbox/{}", file["id"].as_str().unwrap());
    let text_path = format!("/outbox/{}", text["id"].as_str().unwrap());

    let local = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(2))
        .build();
    let dashboard_items = format!("{dashboard}/api/outbox");
    let summary = local
        .get(&dashboard_items)
        .call()
        .unwrap()
        .into_json::<Value>()
        .unwrap();
    assert!(summary[0]["bytes_served"].is_null());
    assert_eq!(summary[1]["bytes_served"], text["size"]);
    assert!(summary[1].get("text").is_none());
    let cancel_url = format!("{dashboard}/api{file_path}/cancel");
    assert!(matches!(
        local
            .post(&cancel_url)
            .set("Origin", "https://example.com")
            .call(),
        Err(ureq::Error::Status(403, _))
    ));

    for invalid in ["bytes=150000-", "bytes=1-2", "bytes=-10", "bytes=1-,2-"] {
        let Err(ureq::Error::Status(416, response)) =
            request("GET", &file_path).set("Range", invalid).call()
        else {
            panic!("invalid range accepted")
        };
        assert_eq!(response.header("Content-Range"), Some("bytes */150000"));
    }
    for (range, offset, code) in [
        (None, 0, 200),
        (Some("bytes=0-"), 0, 206),
        (Some("bytes=54321-"), 54321, 206),
    ] {
        let mut get = request("GET", &file_path).set("TE", "chunked");
        if let Some(range) = range {
            get = get.set("Range", range);
        }
        let response = get.call().unwrap();
        assert_eq!(response.status(), code);
        assert_eq!(
            response.header("Content-Type"),
            Some("application/octet-stream")
        );
        assert_eq!(response.header("Accept-Ranges"), Some("bytes"));
        let len = (expected.len() - offset).to_string();
        assert_eq!(response.header("Content-Length"), Some(len.as_str()));
        let content_range = format!("bytes {offset}-149999/150000");
        assert_eq!(
            response.header("Content-Range"),
            range.map(|_| content_range.as_str())
        );
        let mut served = Vec::new();
        response.into_reader().read_to_end(&mut served).unwrap();
        assert_eq!(served, expected[offset..]);
    }
    let response = request("GET", &text_path).call().unwrap();
    assert_eq!(
        response.header("Content-Type"),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(response.into_string().unwrap(), "Hello from Shelf");
    let progress = api.send_progress(&batch);
    assert_eq!(progress.state, SendState::Sending);
    assert_eq!(progress.bytes_sent, progress.bytes_total);

    for path in [
        &file_path,
        &file_path,
        &text_path,
        &"/outbox/unknown".to_owned(),
    ] {
        let response = request("POST", &format!("{path}/ack")).call().unwrap();
        assert_eq!(response.status(), 204);
        assert!(response.into_string().unwrap().is_empty());
    }
    assert_eq!(api.send_progress(&batch).state, SendState::Done);
    assert_eq!(api.send_progress(&batch).items_done, 2);
    assert!(matches!(
        request("GET", &file_path).call(),
        Err(ureq::Error::Status(404, _))
    ));
    assert!(matches!(
        request("GET", "/outbox/unknown").call(),
        Err(ureq::Error::Status(404, _))
    ));

    let link = api
        .store()
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "https://example.com/phone",
            Origin::device("PC"),
            outbox::now_secs(),
        ))
        .unwrap();
    let cancel = api.send_to_device(&phone, &[link.id]).unwrap();
    let summary = local
        .get(&dashboard_items)
        .call()
        .unwrap()
        .into_json::<Value>()
        .unwrap();
    let id = summary[0]["id"].as_str().unwrap();
    assert_eq!(summary[0]["kind"], "link");
    let cancel_url = format!("{dashboard}/api/outbox/{id}/cancel");
    assert_eq!(local.post(&cancel_url).call().unwrap().status(), 204);
    assert_eq!(api.send_progress(&cancel).state, SendState::Cancelled);
    assert!(matches!(
        request("GET", &format!("/outbox/{id}")).call(),
        Err(ureq::Error::Status(404, _))
    ));

    runtime.request_shutdown();
    web_server.unblock();
    lan_server.unblock();
    web_thread.join().unwrap();
    lan_thread.join().unwrap();
}
