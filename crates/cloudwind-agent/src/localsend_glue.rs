//! Adapter for the opt-in LocalSend service and its dashboard approval queue.

use crate::{
    drops::{DropMode, DropStore},
    runtime::Runtime,
};
use cloudwind_localsend::{
    AcceptPolicy, Decision, IncomingTransfer, PromptPolicy, ReceivePrompt, ReceiveSink,
    ReceivedFile, ReceivedText, Receiver, ReceiverConfig,
};
use cloudwind_shelf_core::{
    now_secs, quick_send_expires_at, DeviceId, ItemStore, Lane, NewItem, Origin, RetentionPolicy,
    TrustedDevice,
};
use serde::Serialize;
use std::{
    io,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

#[derive(Serialize, Clone)]
pub(crate) struct PromptView {
    id: u64,
    alias: String,
    files: Vec<PromptFile>,
    is_inline_text: bool,
    can_always_trust: bool,
}

#[derive(Serialize, Clone)]
struct PromptFile {
    name: String,
    size: u64,
}

struct PendingPrompt {
    view: PromptView,
    request: ReceivePrompt,
    deadline: Instant,
}

#[derive(Default)]
pub(crate) struct PromptQueue {
    // The receiver permits one active offer. A new prompt replaces any cancelled offer.
    pending: Mutex<Option<PendingPrompt>>,
    next_id: AtomicU64,
}

pub(crate) enum PromptError {
    Gone,
    Unverified,
    TrustWrite(anyhow::Error),
}

impl PromptQueue {
    pub(crate) fn push(&self, request: ReceivePrompt, timeout: Duration) {
        let transfer = &request.transfer;
        let view = PromptView {
            id: self.next_id.fetch_add(1, Ordering::Relaxed) + 1,
            alias: transfer.sender.device.alias.clone(),
            files: if transfer.is_inline_text {
                Vec::new()
            } else {
                transfer
                    .files
                    .iter()
                    .map(|file| PromptFile {
                        name: file.file_name.clone(),
                        size: file.size,
                    })
                    .collect()
            },
            is_inline_text: transfer.is_inline_text,
            can_always_trust: transfer.sender.authenticated_fingerprint.is_some(),
        };
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(PendingPrompt {
            view,
            request,
            deadline: Instant::now() + timeout,
        });
    }

    pub(crate) fn list(&self) -> Vec<PromptView> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending
            .as_ref()
            .is_some_and(|p| Instant::now() >= p.deadline)
        {
            *pending = None;
        }
        pending.iter().map(|p| p.view.clone()).collect()
    }

    pub(crate) fn clear(&self) {
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub(crate) fn resolve(
        &self,
        id: u64,
        decision: Decision,
        always_trust: bool,
    ) -> Result<Option<TrustedDevice>, PromptError> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let offer = pending
            .as_ref()
            .filter(|p| p.view.id == id)
            .ok_or(PromptError::Gone)?;
        if Instant::now() >= offer.deadline {
            *pending = None;
            return Err(PromptError::Gone);
        }
        let trusted = if always_trust {
            let sender = &offer.request.transfer.sender;
            let fingerprint = sender
                .authenticated_fingerprint
                .clone()
                .ok_or(PromptError::Unverified)?;
            Some(TrustedDevice {
                id: DeviceId(fingerprint),
                alias: sender.device.alias.clone(),
            })
        } else {
            None
        };
        let offer = pending.take().expect("matched pending LocalSend prompt");
        offer
            .request
            .reply
            .try_send(decision)
            .map_err(|_| PromptError::Gone)?;
        Ok(trusted)
    }
}

pub(crate) fn resolve_prompt(
    runtime: &Runtime,
    id: u64,
    accept: bool,
    always_trust: bool,
) -> Result<(), PromptError> {
    let _settings = runtime.lock_settings();
    if !runtime.localsend_enabled() {
        return Err(PromptError::Gone);
    }
    let decision = if accept {
        Decision::AcceptAll
    } else {
        Decision::Reject
    };
    if let Some(device) = runtime
        .localsend_prompts
        .resolve(id, decision, accept && always_trust)?
    {
        runtime
            .trust_localsend_device(device)
            .map_err(PromptError::TrustWrite)?;
    }
    Ok(())
}

struct RuntimePolicy(Arc<Runtime>);

impl AcceptPolicy for RuntimePolicy {
    fn pin_matches(&self, pin: Option<&str>) -> bool {
        self.0.with_shelf_settings(|s| {
            s.localsend_enabled && PromptPolicy::new([], s.localsend_pin.clone()).pin_matches(pin)
        })
    }

    fn decide(&self, incoming: &IncomingTransfer) -> Option<Decision> {
        let _settings = self.0.lock_settings();
        self.0.with_shelf_settings(|s| {
            if !s.localsend_enabled {
                return Some(Decision::Reject);
            }
            let fingerprint = incoming.sender.authenticated_fingerprint.as_ref()?;
            s.trusted_devices
                .iter()
                .any(|device| device.id.0.eq_ignore_ascii_case(fingerprint))
                .then_some(Decision::AcceptAll)
        })
    }
}

struct AgentSink {
    runtime: Arc<Runtime>,
    drops: Arc<DropStore>,
    store: Arc<dyn ItemStore>,
    prompt_timeout: Duration,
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
        let _settings = self.runtime.lock_settings();
        let policy = RetentionPolicy {
            quick_send_ttl_secs: self.runtime.quick_send_ttl_secs(),
            ..RetentionPolicy::default()
        };
        let now = now_secs();
        let item = NewItem::from_text(
            Lane::QuickSend,
            text.text,
            Origin::device(text.sender.device.alias),
            now,
        )
        .expiring_at(Some(quick_send_expires_at(now, &policy)));
        if let Err(err) = self.store.insert(item) {
            self.runtime
                .record_error("LocalSend could not store a message".into());
            return Err(io::Error::other(err));
        }
        self.runtime.record_drop("LocalSend message", true, true);
        Ok(())
    }

    fn on_prompt(&self, prompt: ReceivePrompt) {
        let _settings = self.runtime.lock_settings();
        if self.runtime.localsend_enabled() {
            self.runtime
                .localsend_prompts
                .push(prompt, self.prompt_timeout);
        }
    }
}

pub(crate) fn start(
    config: ReceiverConfig,
    runtime: Arc<Runtime>,
    drops: Arc<DropStore>,
    store: Arc<dyn ItemStore>,
) -> anyhow::Result<Receiver> {
    let sink = Arc::new(AgentSink {
        runtime: runtime.clone(),
        drops,
        store,
        prompt_timeout: config.prompt_timeout,
    });
    let policy = Arc::new(RuntimePolicy(runtime.clone()));
    let receiver = Receiver::start(config, policy, sink).map_err(anyhow::Error::from_boxed)?;
    runtime.record_info(format!(
        "LocalSend listening on port {}",
        receiver.addr().port()
    ));
    Ok(receiver)
}
