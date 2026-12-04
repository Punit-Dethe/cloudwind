//! A cheap "there may be work" signal, so the Shelf worker threads can sleep until a store
//! event, a settings change or shutdown instead of polling on a short timer.

use std::{
    sync::{Arc, Condvar, Mutex, Weak},
    time::Duration,
};

#[derive(Default)]
pub(crate) struct Wake {
    pending: Mutex<bool>,
    cv: Condvar,
    /// Thread blocked in [`Wake::wait_or_message`], which also needs a posted message.
    #[cfg(windows)]
    thread: std::sync::atomic::AtomicU32,
}

impl Wake {
    pub(crate) fn new() -> Arc<Self> {
        Arc::default()
    }

    pub(crate) fn wake(&self) {
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.cv.notify_one();
        #[cfg(windows)]
        {
            use std::sync::atomic::Ordering;
            use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_NULL};
            let thread = self.thread.load(Ordering::Acquire);
            if thread != 0 {
                unsafe { PostThreadMessageW(thread, WM_NULL, 0, 0) };
            }
        }
    }

    /// A hook that wakes this signal for as long as it exists. For [`crate::runtime::Runtime::
    /// watch_settings`] (returns whether to keep watching) and store subscriptions.
    pub(crate) fn hook(self: &Arc<Self>) -> impl Fn() -> bool + Send + Sync + 'static {
        let weak: Weak<Self> = Arc::downgrade(self);
        move || {
            let Some(wake) = weak.upgrade() else {
                return false;
            };
            wake.wake();
            true
        }
    }

    /// Wait until woken or `timeout`, then clear the signal.
    pub(crate) fn wait(&self, timeout: Duration) {
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut pending = if *pending {
            pending
        } else {
            self.cv
                .wait_timeout(pending, timeout)
                .unwrap_or_else(|e| e.into_inner())
                .0
        };
        *pending = false;
    }

    /// Like [`Wake::wait`], but a window message for the calling thread (a hotkey) also ends the
    /// wait. The caller pumps its messages afterwards; only one thread may use this.
    #[cfg(windows)]
    pub(crate) fn wait_or_message(&self, timeout: Duration) {
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::{
            System::Threading::GetCurrentThreadId,
            UI::WindowsAndMessaging::{
                MsgWaitForMultipleObjectsEx, PeekMessageW, MSG, MWMO_INPUTAVAILABLE, PM_NOREMOVE,
                QS_ALLINPUT,
            },
        };
        if self.thread.load(Ordering::Acquire) == 0 {
            // Make sure the thread has a message queue before anyone posts to it.
            let mut msg = MSG::default();
            unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) };
            self.thread
                .store(unsafe { GetCurrentThreadId() }, Ordering::Release);
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if !std::mem::take(&mut *pending) {
            drop(pending);
            // A wake after the check posts a message, which ends this wait at once.
            let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
            unsafe {
                MsgWaitForMultipleObjectsEx(
                    0,
                    std::ptr::null(),
                    ms,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            };
            pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            *pending = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{thread, time::Instant};

    use super::*;

    #[test]
    fn wait_returns_early_when_woken_and_times_out_otherwise() {
        let wake = Wake::new();
        let start = Instant::now();
        wake.wait(Duration::from_millis(30));
        assert!(start.elapsed() >= Duration::from_millis(25));

        // A wake that happened before the wait is not lost.
        wake.wake();
        let start = Instant::now();
        wake.wait(Duration::from_secs(5));
        assert!(start.elapsed() < Duration::from_secs(1));

        let waker = wake.clone();
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            waker.wake();
        });
        let start = Instant::now();
        wake.wait(Duration::from_secs(5));
        assert!(start.elapsed() < Duration::from_secs(1));
        handle.join().unwrap();
    }

    #[test]
    fn hook_stops_once_the_signal_is_gone() {
        let wake = Wake::new();
        let hook = wake.hook();
        assert!(hook());
        drop(wake);
        assert!(!hook());
    }

    #[test]
    fn settings_changes_and_shutdown_wake_runtime_watchers() {
        let dir = tempfile::tempdir().unwrap();
        let rt = crate::runtime::Runtime::new(
            None,
            dir.path().join("photos"),
            dir.path().join("files"),
            dir.path().join("received"),
            3600,
            0,
            0,
            60,
            true,
            String::new(),
            None,
            None,
            String::new(),
        );
        let wake = Wake::new();
        rt.watch_settings(wake.hook());
        let woken = || {
            let start = Instant::now();
            wake.wait(Duration::from_secs(5));
            start.elapsed() < Duration::from_secs(1)
        };
        rt.load_shelf_settings(cloudwind_shelf_core::ShelfSettings::default());
        assert!(woken(), "settings change");
        rt.request_shutdown();
        assert!(woken(), "shutdown request");
    }

    #[cfg(windows)]
    #[test]
    fn wait_or_message_wakes_from_another_thread() {
        let wake = Wake::new();
        // Bind this thread first (short timeout), then wake it from elsewhere.
        wake.wait_or_message(Duration::from_millis(1));
        let waker = wake.clone();
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            waker.wake();
        });
        let start = Instant::now();
        wake.wait_or_message(Duration::from_secs(5));
        assert!(start.elapsed() < Duration::from_secs(1));
        handle.join().unwrap();
    }
}
