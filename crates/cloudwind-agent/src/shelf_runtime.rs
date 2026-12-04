//! Shelf lifetime and native input registration. The UI handle can queue work on any UI loop.

use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Weak,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::Result;
use cloudwind_localsend::ReceiverConfig;
use cloudwind_shelf_core::{sqlite::SqliteStore, ItemId, Lane, ShelfApi, ShelfEvent};

use crate::{
    drops::DropStore, localsend_glue, runtime::Runtime, shelf_api::AgentShelfApi,
    shelf_bridge::ShelfBridge,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ShowReason {
    #[cfg(windows)]
    Hotkey,
    Arrival(ItemId),
}

/// These calls may come from the registration thread or the tray. Implementations should
/// queue work and return promptly.
pub(crate) trait ShelfUiHandle: Send + Sync {
    fn show(&self, reason: ShowReason);
    fn hide(&self);
    #[cfg_attr(not(windows), allow(dead_code))]
    fn toggle(&self);
    #[cfg_attr(not(windows), allow(dead_code))]
    fn enter_drag_mode(&self);
}

pub(crate) struct LogShelfUi(Weak<Runtime>);

impl LogShelfUi {
    pub(crate) fn new(runtime: &Arc<Runtime>) -> Self {
        Self(Arc::downgrade(runtime))
    }

    fn log(&self, message: String) {
        if let Some(runtime) = self.0.upgrade() {
            runtime.record_info(message);
        }
    }
}

impl ShelfUiHandle for LogShelfUi {
    fn show(&self, reason: ShowReason) {
        self.log(format!("Shelf preview: show ({reason:?})"));
    }

    fn hide(&self) {
        self.log("Shelf preview: hide".into());
    }

    fn toggle(&self) {
        self.log("Shelf preview: toggle".into());
    }

    fn enter_drag_mode(&self) {
        self.log("Shelf preview: enter drag mode".into());
    }
}

pub(crate) struct ShelfRuntime {
    api: Arc<AgentShelfApi>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl ShelfRuntime {
    pub(crate) fn start(
        state_dir: &Path,
        runtime: Arc<Runtime>,
        drops: Arc<DropStore>,
        ui: Arc<dyn ShelfUiHandle>,
    ) -> Result<Self> {
        let store = Arc::new(SqliteStore::open_in_state_dir(state_dir)?);
        let bridge = Arc::new(ShelfBridge::new(store, runtime.quick_send_ttl_secs()));
        bridge.import_drops_json(state_dir)?;
        bridge.reconcile(&drops)?;
        bridge.set_quick_ttl(runtime.quick_send_ttl_secs())?;

        let api = Arc::new(AgentShelfApi::new(
            runtime.clone(),
            drops.clone(),
            bridge.clone(),
        ));
        let store = api.store();
        let events = store.subscribe();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_rt = runtime.clone();
        let worker_drops = drops.clone();
        let worker_ui = ui.clone();
        let worker_api = api.clone();
        let config = ReceiverConfig::new(
            state_dir.join("localsend-identity.pem"),
            state_dir.join("localsend-staging"),
        );
        drops.set_observer(bridge.clone());
        // WP-M2b: clipboard capture, thumbnails, link previews; stopped with this worker.
        let services =
            crate::shelf_services::ShelfServices::start(runtime.clone(), bridge.store().clone());
        let worker = thread::Builder::new()
            .name("shelf-runtime".into())
            .spawn(move || {
                let _services = services;
                let mut receiving = false;
                let mut receiver = None;
                let mut peers = None;
                let mut trusted_devices = Vec::new();
                let mut was_enabled = worker_rt.with_shelf_settings(|s| s.enabled);
                while !worker_stop.load(Ordering::Relaxed) && !worker_rt.is_shutdown() {
                    let enabled = worker_rt.with_shelf_settings(|s| s.enabled);
                    if was_enabled && !enabled {
                        worker_ui.hide();
                    }
                    was_enabled = enabled;
                    let receive = worker_rt.localsend_enabled();
                    if receiving != receive {
                        receiving = receive;
                        if receive {
                            receiver = match localsend_glue::start(
                                config.clone(),
                                worker_rt.clone(),
                                worker_drops.clone(),
                                store.clone(),
                            ) {
                                Ok(receiver) => Some(receiver),
                                Err(err) => {
                                    worker_rt.record_error(format!(
                                        "LocalSend could not start: {err:#}"
                                    ));
                                    None
                                }
                            };
                            let sender =
                                receiver.as_ref().map(cloudwind_localsend::Receiver::sender);
                            peers = sender.as_ref().map(cloudwind_localsend::Sender::subscribe);
                            worker_api.set_sender(sender);
                        } else {
                            peers = None;
                            worker_api.set_sender(None);
                            drop(receiver.take());
                        }
                    }

                    let trust_changed = worker_rt.with_shelf_settings(|s| {
                        if trusted_devices == s.trusted_devices {
                            return false;
                        }
                        trusted_devices.clone_from(&s.trusted_devices);
                        true
                    });
                    let peers_changed = peers.as_ref().is_some_and(|rx| rx.try_iter().count() > 0);
                    if trust_changed || peers_changed {
                        worker_api.notify_devices();
                    }

                    if let Ok(ShelfEvent::Added(id)) =
                        events.recv_timeout(Duration::from_millis(32))
                    {
                        if worker_rt.with_shelf_settings(|s| s.enabled && s.auto_reveal)
                            && store
                                .get(&id)
                                .is_some_and(|item| item.lane == Lane::QuickSend)
                            && !arrival_suppressed()
                        {
                            worker_ui.show(ShowReason::Arrival(id));
                        }
                    }
                }
                worker_api.set_sender(None);
                drop(receiver);
                worker_rt.localsend_prompts.clear();
            })
            .inspect_err(|_| drops.clear_observer())?;
        let _ = runtime.shelf_bridge.set(bridge);
        Ok(Self {
            api,
            stop,
            worker: Some(worker),
        })
    }

    pub(crate) fn api(&self) -> Arc<AgentShelfApi> {
        self.api.clone()
    }
}

impl Drop for ShelfRuntime {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(windows)]
use windows::arrival_suppressed;
#[cfg(windows)]
pub(crate) use windows::NativeInputs;

#[cfg(not(windows))]
fn arrival_suppressed() -> bool {
    false
}

#[cfg(windows)]
mod windows {
    use std::sync::Arc;

    use cloudwind_platform::{create_hot_zone, register_global_hotkey, Edge, HotZone, HotkeyGuard};
    use cloudwind_shelf_core::ShelfEdge;
    use windows_sys::Win32::{
        Foundation::RECT,
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
            Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONULL},
        },
        UI::{
            Shell::{SHQueryUserNotificationState, QUNS_NOT_PRESENT, QUNS_RUNNING_D3D_FULL_SCREEN},
            WindowsAndMessaging::{
                GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetWindowRect, IsIconic,
                IsZoomed,
            },
        },
    };

    use super::{Runtime, ShelfUiHandle, ShowReason};

    #[derive(Default)]
    pub(crate) struct NativeInputs {
        hotkey_spec: Option<String>,
        hotkey: Option<HotkeyGuard>,
        hot_zone_edge: Option<ShelfEdge>,
        hot_zone: Option<HotZone>,
    }

    impl NativeInputs {
        pub(crate) fn refresh(
            &mut self,
            runtime: &Arc<Runtime>,
            ui: &Arc<dyn ShelfUiHandle>,
            notch_mapped: bool,
        ) {
            let (hotkey_change, edge) = runtime.with_shelf_settings(|s| {
                let hotkey = s.enabled.then_some(s.hotkey.as_str());
                let hotkey_change =
                    (hotkey != self.hotkey_spec.as_deref()).then(|| hotkey.map(str::to_owned));
                // The OLE strip itself hit-tests even before a drag enters it. While
                // the notch is mapped its own alpha mask owns the shelf's hit area.
                let edge = (s.enabled && s.hot_zone_enabled
                    && !(notch_mapped && s.hot_zone_edge == ShelfEdge::Top))
                    .then_some(s.hot_zone_edge);
                (hotkey_change, edge)
            });
            if let Some(spec) = hotkey_change {
                self.hotkey.take();
                self.hotkey_spec = spec;
                if let Some(spec) = &self.hotkey_spec {
                    let ui = ui.clone();
                    let rt = runtime.clone();
                    match register_global_hotkey(
                        spec,
                        Box::new(move || {
                            if rt.with_shelf_settings(|s| s.enabled) {
                                ui.show(ShowReason::Hotkey);
                            }
                        }),
                    ) {
                        Ok(guard) => self.hotkey = Some(guard),
                        Err(err) => {
                            runtime.record_error(format!("Shelf hotkey unavailable: {err}"))
                        }
                    }
                }
            }
            if edge != self.hot_zone_edge {
                self.hot_zone.take();
                self.hot_zone_edge = edge;
                if let Some(edge) = edge {
                    let edge = match edge {
                        ShelfEdge::Top => Edge::Top,
                        ShelfEdge::Bottom => Edge::Bottom,
                        ShelfEdge::Left => Edge::Left,
                        ShelfEdge::Right => Edge::Right,
                    };
                    let ui = ui.clone();
                    let rt = runtime.clone();
                    match create_hot_zone(
                        edge,
                        3,
                        Box::new(move || {
                            if rt.with_shelf_settings(|s| s.enabled && s.hot_zone_enabled) {
                                ui.enter_drag_mode();
                            }
                        }),
                    ) {
                        Ok(guard) => self.hot_zone = Some(guard),
                        Err(err) => {
                            runtime.record_error(format!("Shelf hot zone unavailable: {err}"))
                        }
                    }
                }
            }
        }
    }

    pub(super) fn arrival_suppressed() -> bool {
        unsafe {
            let mut state = 0;
            if SHQueryUserNotificationState(&mut state) >= 0
                && matches!(state, QUNS_NOT_PRESENT | QUNS_RUNNING_D3D_FULL_SCREEN)
            {
                return true;
            }
            let window = GetForegroundWindow();
            if window.is_null()
                || window == GetDesktopWindow()
                || window == GetShellWindow()
                || IsIconic(window) != 0
                || IsZoomed(window) != 0
            {
                return false;
            }
            let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONULL);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return false;
            }
            let mut frame = RECT::default();
            let result = DwmGetWindowAttribute(
                window,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                std::ptr::from_mut(&mut frame).cast(),
                size_of::<RECT>() as u32,
            );
            if result < 0 && GetWindowRect(window, &mut frame) == 0 {
                return false;
            }
            let bounds = info.rcMonitor;
            frame.left <= bounds.left
                && frame.top <= bounds.top
                && frame.right >= bounds.right
                && frame.bottom >= bounds.bottom
        }
    }
}
