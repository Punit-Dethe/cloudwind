//! Adapter for the opt-in LocalSend service. The Shelf supplies prompt and text handlers.

use crate::{
    drops::{DropMode, DropStore},
    runtime::Runtime,
};
use cloudwind_localsend::{
    AcceptPolicy, ReceivePrompt, ReceiveSink, ReceivedFile, ReceivedText, Receiver, ReceiverConfig,
};
use std::{io, sync::Arc};

struct AgentSink {
    runtime: Arc<Runtime>,
    drops: Arc<DropStore>,
    prompt: Box<dyn Fn(ReceivePrompt) + Send + Sync>,
    text: Box<dyn Fn(ReceivedText) -> io::Result<()> + Send + Sync>,
}

impl ReceiveSink for AgentSink {
    fn on_file(&self, file: ReceivedFile) -> io::Result<()> {
        let placed = self.drops.place(
            &self.runtime.receive_dir(),
            &file.temp_path,
            &file.file_name,
            DropMode::Quick,
            "localsend",
            None,
            &file.sha256,
        );
        match placed {
            Ok(item) => {
                self.runtime.record_drop(&item.name, true, true);
                Ok(())
            }
            Err(err) => {
                self.runtime
                    .record_error(format!("LocalSend could not place a file: {err:#}"));
                Err(io::Error::other(err))
            }
        }
    }

    fn on_text(&self, text: ReceivedText) -> io::Result<()> {
        (self.text)(text)?;
        self.runtime.record_drop("LocalSend message", true, true);
        Ok(())
    }

    fn on_prompt(&self, prompt: ReceivePrompt) {
        (self.prompt)(prompt);
    }
}

pub(crate) fn start(
    config: ReceiverConfig,
    runtime: Arc<Runtime>,
    drops: Arc<DropStore>,
    policy: Arc<dyn AcceptPolicy>,
    prompt: impl Fn(ReceivePrompt) + Send + Sync + 'static,
    text: impl Fn(ReceivedText) -> io::Result<()> + Send + Sync + 'static,
) -> anyhow::Result<Receiver> {
    let sink = Arc::new(AgentSink {
        runtime: runtime.clone(),
        drops,
        prompt: Box::new(prompt),
        text: Box::new(text),
    });
    let receiver = Receiver::start(config, policy, sink).map_err(anyhow::Error::from_boxed)?;
    runtime.record_info(format!(
        "LocalSend listening on port {}",
        receiver.addr().port()
    ));
    Ok(receiver)
}
