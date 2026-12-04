use std::{mem, ptr, slice};

use windows_sys::Win32::{
    Foundation::{HWND, POINT, SIZE},
    Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
        AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HDC,
        HGDIOBJ,
    },
    UI::WindowsAndMessaging::{
        SystemParametersInfoW, UpdateLayeredWindow, SPI_GETCLIENTAREAANIMATION, ULW_ALPHA,
    },
};

use super::{hwnd, last_error, window::apply_layered_style};
use crate::{PlatformError, Result, ShelfWindowHandle, Size};

pub fn client_area_animations() -> bool {
    let mut enabled = 1i32;
    unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast(), 0);
    }
    enabled != 0
}

/// A top-down DIB for per-pixel alpha. The HWND remains owned by the caller.
/// Use this surface only on the HWND's owning thread and release it before destroying the HWND.
pub struct LayeredSurface {
    hwnd: HWND,
    dib: Option<Dib>,
}

impl LayeredSurface {
    pub fn new(window: &ShelfWindowHandle) -> Result<Self> {
        let hwnd = hwnd(window)?;
        apply_layered_style(window)?;
        Ok(Self { hwnd, dib: None })
    }

    pub fn release_buffer(&mut self) {
        self.dib = None;
    }

    pub fn present_rgba(&mut self, size: Size, rgba: &[u8]) -> Result<()> {
        let len = (size.width as usize)
            .checked_mul(size.height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .filter(|len| *len == rgba.len() && *len > 0 && *len <= isize::MAX as usize);
        if len.is_none() {
            return Err(PlatformError::InvalidArgument(
                "invalid layered window frame".into(),
            ));
        }
        self.present_premultiplied_bgra_with(size, |pixels| {
            for (src, dst) in rgba.chunks_exact(4).zip(pixels.chunks_exact_mut(4)) {
                let [red, green, blue, alpha] = [src[0], src[1], src[2], src[3]];
                if alpha == 255 {
                    dst.copy_from_slice(&[blue, green, red, alpha]);
                } else {
                    let premultiply =
                        |c: u8| ((u16::from(c) * u16::from(alpha) + 127) / 255) as u8;
                    dst.copy_from_slice(&[
                        premultiply(blue),
                        premultiply(green),
                        premultiply(red),
                        alpha,
                    ]);
                }
            }
        })
    }

    /// Render premultiplied BGRA8 pixels directly into the layered DIB and present via
    /// `UpdateLayeredWindow`, avoiding an intermediate frame buffer copy.
    pub fn present_premultiplied_bgra_with(
        &mut self,
        size: Size,
        draw: impl FnOnce(&mut [u8]),
    ) -> Result<()> {
        let len = (size.width as usize)
            .checked_mul(size.height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .filter(|len| *len > 0 && *len <= isize::MAX as usize);
        let (Some(len), Ok(width), Ok(height)) =
            (len, i32::try_from(size.width), i32::try_from(size.height))
        else {
            return Err(PlatformError::InvalidArgument(
                "invalid layered window frame".into(),
            ));
        };
        if self.dib.as_ref().is_none_or(|dib| dib.size != size) {
            self.dib = Some(Dib::new(size, width, height)?);
        }
        let dib = self.dib.as_mut().expect("frame size allocated");
        let pixels = unsafe { slice::from_raw_parts_mut(dib.pixels, len) };
        draw(pixels);
        let physical = SIZE {
            cx: width,
            cy: height,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // Passing no destination point keeps the HWND's origin. Windows uses the DIB's
        // alpha channel for native hit testing, including against other processes.
        if unsafe {
            UpdateLayeredWindow(
                self.hwnd,
                ptr::null_mut(),
                ptr::null(),
                &physical,
                dib.dc,
                &POINT::default(),
                0,
                &blend,
                ULW_ALPHA,
            )
        } == 0
        {
            return Err(last_error("UpdateLayeredWindow"));
        }
        Ok(())
    }
}

struct Dib {
    size: Size,
    dc: HDC,
    bitmap: HGDIOBJ,
    previous: HGDIOBJ,
    pixels: *mut u8,
}

impl Dib {
    fn new(size: Size, width: i32, height: i32) -> Result<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = unsafe { CreateCompatibleDC(ptr::null_mut()) };
        if dc.is_null() {
            return Err(last_error("CreateCompatibleDC"));
        }
        let mut pixels = ptr::null_mut();
        let bitmap =
            unsafe { CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut pixels, ptr::null_mut(), 0) };
        if bitmap.is_null() {
            let error = last_error("CreateDIBSection");
            unsafe { DeleteDC(dc) };
            return Err(error);
        }
        let previous = unsafe { SelectObject(dc, bitmap) };
        if previous.is_null() {
            let error = last_error("SelectObject");
            unsafe {
                DeleteObject(bitmap);
                DeleteDC(dc);
            }
            return Err(error);
        }
        Ok(Self {
            size,
            dc,
            bitmap,
            previous,
            pixels: pixels.cast(),
        })
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}
