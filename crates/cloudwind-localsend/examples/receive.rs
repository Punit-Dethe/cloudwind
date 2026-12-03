use cloudwind_localsend::{
    Decision, PeerInfo, PromptPolicy, ReceivePrompt, ReceiveSink, ReceivedFile, ReceivedText,
    Receiver, ReceiverConfig, DEFAULT_PORT,
};
use std::{env, fs, io, path::PathBuf, sync::Arc, thread};

struct FolderSink {
    folder: PathBuf,
    reject: bool,
}

impl ReceiveSink for FolderSink {
    fn on_file(&self, file: ReceivedFile) -> io::Result<()> {
        let mut copy = tempfile::NamedTempFile::new_in(&self.folder)?;
        io::copy(&mut fs::File::open(file.temp_path)?, copy.as_file_mut())?;
        let (stem, extension) = file
            .file_name
            .rsplit_once('.')
            .filter(|(stem, _)| !stem.is_empty())
            .map_or((file.file_name.as_str(), ""), |(stem, _)| {
                (stem, &file.file_name[stem.len()..])
            });
        for index in 0.. {
            let name = if index == 0 {
                file.file_name.clone()
            } else {
                format!("{stem} ({index}){extension}")
            };
            let target = self.folder.join(name);
            if target.try_exists()? {
                continue;
            }
            match copy.persist_noclobber(&target) {
                Ok(_) => {
                    println!(
                        "Received {} from {:?} ({} bytes, SHA-256 {})",
                        target.display(),
                        file.sender.device.alias,
                        file.size,
                        file.sha256
                    );
                    return Ok(());
                }
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                    copy = error.file
                }
                Err(error) => return Err(error.error),
            }
        }
        unreachable!("unbounded file-name suffixes")
    }

    fn on_text(&self, message: ReceivedText) -> io::Result<()> {
        println!(
            "Message from {:?}: {:?}",
            message.sender.device.alias, message.text
        );
        Ok(())
    }

    fn on_prompt(&self, prompt: ReceivePrompt) {
        let decision = if self.reject {
            Decision::Reject
        } else {
            Decision::AcceptAll
        };
        println!(
            "Offer from {:?}: {decision:?}",
            prompt.transfer.sender.device.alias
        );
        let _ = prompt.reply.try_send(decision);
    }

    fn on_peer(&self, peer: PeerInfo) {
        println!("Discovered {:?} at {}", peer.device.alias, peer.ip);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut args = env::args_os().skip(1);
    let folder = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("localsend-received"));
    let mut port = DEFAULT_PORT;
    let mut reject = false;
    for arg in args {
        if arg == "--reject" {
            reject = true;
        } else {
            port = arg.to_string_lossy().parse::<u16>()?;
        }
    }

    let state = folder.join(".localsend");
    let mut config = ReceiverConfig::new(state.join("identity.pem"), state.join("staging"));
    config.port = port;
    let policy = PromptPolicy::new([], env::var("CLOUDWIND_LOCALSEND_PIN").ok());
    let sink = FolderSink { folder, reject };
    let receiver = Receiver::start(config, Arc::new(policy), Arc::new(sink))?;
    println!(
        "LocalSend HTTPS listening on {} as {:?} ({})",
        receiver.addr(),
        receiver.device().alias,
        receiver.device().fingerprint
    );
    loop {
        thread::park();
    }
}
