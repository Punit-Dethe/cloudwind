use std::{
    marker::PhantomData,
    panic::{catch_unwind, AssertUnwindSafe},
    rc::Rc,
};

use windows::{
    core::{Error, HRESULT},
    Win32::{
        Foundation::{HGLOBAL, HWND},
        System::{
            Com::{
                IDataObject, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
            },
            Memory::{
                GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
            },
            Ole::{OleInitialize, OleUninitialize, ReleaseStgMedium},
            Threading::GetCurrentThreadId,
        },
        UI::WindowsAndMessaging::GetWindowThreadProcessId,
    },
};

use crate::{PlatformError, Result, ShelfWindowHandle};

pub(super) struct Apartment(PhantomData<Rc<()>>);

impl Apartment {
    pub fn enter() -> Result<Self> {
        unsafe { OleInitialize(None) }.map_err(os_error("OleInitialize"))?;
        Ok(Self(PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // OleInitialize must be balanced for S_FALSE (already initialized) as well as S_OK.
        unsafe { OleUninitialize() };
    }
}

pub(super) fn owned_hwnd(handle: &ShelfWindowHandle) -> Result<HWND> {
    let Some(raw) = handle.hwnd() else {
        return Err(PlatformError::InvalidArgument(
            "expected a Win32 HWND".into(),
        ));
    };
    let hwnd = HWND(raw as _);
    if unsafe { GetWindowThreadProcessId(hwnd, None) != GetCurrentThreadId() } {
        return Err(PlatformError::InvalidArgument(
            "expected a live window owned by this UI thread".into(),
        ));
    }
    Ok(hwnd)
}

pub(super) fn os_error(op: &'static str) -> impl FnOnce(Error) -> PlatformError {
    move |error| hresult(op, error.code())
}

pub(super) fn hresult(op: &'static str, code: HRESULT) -> PlatformError {
    PlatformError::Os {
        op,
        code: i64::from(code.0 as u32),
    }
}

pub(super) fn last_error(op: &'static str) -> PlatformError {
    PlatformError::Os {
        op,
        code: i64::from(unsafe { windows::Win32::Foundation::GetLastError() }.0),
    }
}

pub(super) fn ffi<T>(fallback: impl FnOnce() -> T, f: impl FnOnce() -> T) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => result,
        Err(payload) => {
            // A custom Rust panic payload may itself panic when destroyed.
            if let Err(second) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
                std::mem::forget(second);
            }
            fallback()
        }
    }
}

pub(super) fn global_format(id: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: id,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
        ..Default::default()
    }
}

pub(super) fn store_bytes(data: &IDataObject, id: u16, bytes: &[u8]) -> Result<()> {
    // Zero allocation padding as another process can inspect the full GlobalSize.
    let global = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len()) }
        .map_err(os_error("GlobalAlloc"))?;
    let mut owned = OwnedMedium(STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: global },
        ..Default::default()
    });
    {
        let lock = GlobalLockGuard::new(global).ok_or_else(|| last_error("GlobalLock"))?;
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), lock.pointer, bytes.len()) };
    }
    unsafe { data.SetData(&global_format(id), &owned.0, true) }
        .map_err(os_error("IDataObject::SetData"))?;
    // The data object took ownership of the medium.
    owned.0 = STGMEDIUM::default();
    Ok(())
}

pub(super) fn read_bytes<T>(
    data: &IDataObject,
    id: u16,
    limit: usize,
    read: impl FnOnce(&[u8]) -> Option<T>,
) -> Option<T> {
    let medium = OwnedMedium(unsafe { data.GetData(&global_format(id)) }.ok()?);
    if medium.0.tymed != TYMED_HGLOBAL.0 as u32 {
        return None;
    }
    let global = unsafe { medium.0.u.hGlobal };
    let size = unsafe { GlobalSize(global) };
    if size == 0 || size > limit {
        return None;
    }
    let lock = GlobalLockGuard::new(global)?;
    read(unsafe { std::slice::from_raw_parts(lock.pointer, size) })
}

struct OwnedMedium(STGMEDIUM);

impl Drop for OwnedMedium {
    fn drop(&mut self) {
        unsafe { ReleaseStgMedium(&mut self.0) };
    }
}

struct GlobalLockGuard {
    handle: HGLOBAL,
    pointer: *mut u8,
}

impl GlobalLockGuard {
    fn new(handle: HGLOBAL) -> Option<Self> {
        let pointer = unsafe { GlobalLock(handle) }.cast::<u8>();
        if pointer.is_null() {
            return None;
        }
        Some(Self { handle, pointer })
    }
}

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        let _ = unsafe { GlobalUnlock(self.handle) };
    }
}
