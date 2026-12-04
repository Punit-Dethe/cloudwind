//! Throughput benchmark for the direct (LAN) receiver with a Rust client (rustls via ureq, like the
//! LocalSend sender in `cloudwind-localsend/examples/bench.rs`), so both PC servers are measured with
//! the same client stack. Used for docs/LAN_SPEED.md.
//!
//! ```text
//! cargo run --release -p cloudwind-agent --example lan_bench -- <cloudwind.exe> <folder> [--ip 127.0.0.1] [--parallel 1]
//! ```
//!
//! Starts the given agent with a throwaway config next to `<folder>`, sends every file in `<folder>`
//! as Save to PC (`PUT /lan/v1/file/{sha}`, hashes computed up front and not timed), then stops it.

use std::{
    fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
    DigitallySignedStruct, SignatureScheme,
};
use sha2::{Digest, Sha256};

/// Trusts exactly the certificate whose SHA-256 is pinned, like the phone does.
#[derive(Debug)]
struct Pinned(String, Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(&self, cert: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        if hex(&Sha256::digest(cert.as_ref())) == self.0 {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("certificate does not match".into()))
        }
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.1.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.1.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.1.signature_verification_algorithms.supported_schemes()
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let usage = "usage: lan_bench <cloudwind.exe> <folder> [--ip a.b.c.d] [--parallel n]";
    let bin = PathBuf::from(args.next().ok_or_else(|| anyhow::anyhow!(usage))?);
    let folder = PathBuf::from(args.next().ok_or_else(|| anyhow::anyhow!(usage))?);
    let (mut ip, mut parallel, mut delivery) = ("127.0.0.1".to_string(), 1usize, "save".to_string());
    while let Some(a) = args.next() {
        let v = args.next().ok_or_else(|| anyhow::anyhow!(usage))?;
        match a.as_str() {
            "--ip" => ip = v,
            "--parallel" => parallel = v.parse()?,
            "--delivery" => delivery = v,
            _ => anyhow::bail!(usage),
        }
    }

    let mut files: Vec<PathBuf> = fs::read_dir(&folder)?.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_file()).collect();
    files.sort();
    let items: Vec<(PathBuf, String, u64)> = files
        .iter()
        .map(|p| {
            let data = fs::read(p).unwrap();
            (p.clone(), hex(&Sha256::digest(&data)), data.len() as u64)
        })
        .collect();
    let total: u64 = items.iter().map(|i| i.2).sum();

    let dir = folder.parent().unwrap().join("bench-pc-rust");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("inbox"))?;
    let cfg = dir.join("c.json");
    let st = Command::new(&bin).args(["--config", cfg.to_str().unwrap(), "init", "--library"]).arg(dir.join("photos")).arg("--inbox").arg(dir.join("inbox")).stdout(Stdio::null()).status()?;
    anyhow::ensure!(st.success(), "init failed");
    let mut config: serde_json::Value = serde_json::from_slice(&fs::read(&cfg)?)?;
    config["receive_dir"] = dir.join("received").to_string_lossy().into();
    config["files_dir"] = dir.join("files").to_string_lossy().into();
    fs::write(&cfg, config.to_string())?;
    let key = cloudwind_core::LibraryKey::from_base64(config["key"].as_str().unwrap())?;
    let mut child = Command::new(&bin)
        .args(["--config", cfg.to_str().unwrap(), "run", "--bind", &ip, "--port", "0", "--interval", "3600", "--no-ui", "--no-tray"])
        .stdout(Stdio::piped())
        .spawn()?;
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line)?;
    std::thread::spawn(move || for _ in out.lines() {});
    let (port, fp) = {
        let rest = line.split_once(':').map(|(_, r)| r).unwrap_or("");
        let port: u16 = rest.split(' ').next().unwrap_or("").trim().parse()?;
        let fp = line.split("certificate ").nth(1).unwrap_or("").trim_end_matches([')', '\n', '\r']).to_string();
        (port, fp)
    };

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned(fp, provider)))
        .with_no_client_auth();
    let agent = ureq::AgentBuilder::new().tls_config(Arc::new(tls)).timeout(Duration::from_secs(120)).build();
    let auth = format!("Bearer {}", key.lan_auth_token());
    let base = format!("https://{ip}:{port}");

    let next = Arc::new(AtomicUsize::new(0));
    let items = Arc::new(items);
    let started = Instant::now();
    let workers: Vec<_> = (0..parallel)
        .map(|_| {
            let (agent, auth, base, next, items, delivery) = (agent.clone(), auth.clone(), base.clone(), next.clone(), items.clone(), delivery.clone());
            std::thread::spawn(move || -> anyhow::Result<()> {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((path, sha, size)) = items.get(i) else { return Ok(()) };
                    let name = path.file_name().unwrap().to_string_lossy();
                    let file = fs::File::open(path)?;
                    let r = agent
                        .put(&format!("{base}/lan/v1/file/{sha}?size={size}&offset=0&name={name}&delivery={delivery}"))
                        .set("Authorization", &auth)
                        .set("Content-Length", &size.to_string())
                        .send(file)?;
                    let mut body = String::new();
                    r.into_reader().read_to_string(&mut body)?;
                    anyhow::ensure!(body.contains("\"stored\":true"), "unexpected reply {body}");
                }
            })
        })
        .collect();
    for w in workers {
        w.join().unwrap()?;
    }
    let secs = started.elapsed().as_secs_f64();
    println!(
        "cloudwind {} files {:.1} MB in {:.3}s = {:.1} MB/s, {:.2} ms/file (parallel {parallel}, {ip}, {})",
        items.len(),
        total as f64 / 1e6,
        secs,
        total as f64 / 1e6 / secs,
        secs * 1000.0 / items.len() as f64,
        bin.file_name().unwrap().to_string_lossy()
    );
    let _ = child.kill();
    let _ = child.wait();
    std::thread::sleep(Duration::from_millis(300));
    remove(&dir);
    Ok(())
}

fn remove(dir: &Path) {
    for _ in 0..10 {
        if fs::remove_dir_all(dir).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
