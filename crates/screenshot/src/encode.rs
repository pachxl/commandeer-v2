//! PNG encoding through WIC and the image clipboard (CF_DIBV5 + CF_DIB +
//! registered "PNG"). COM must be initialised on the calling thread.

use std::time::Duration;

use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat32bppBGR,
    IWICBitmapFrameEncode, IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, GetHGlobalFromStream, IPropertyBag2};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER, STATFLAG_NONAME, STATSTG};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5};

use crate::raster::build_dib;

/// Encode a BGRA image (alpha ignored) as an opaque 24-bit PNG.
pub fn encode_png(bgra: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    let e = |what: &str| {
        let what = what.to_string();
        move |err: windows::core::Error| format!("PNG encode ({what}): {err}")
    };
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(e("factory"))?;
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true).map_err(e("stream"))?;
        let encoder = factory
            .CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())
            .map_err(e("encoder"))?;
        encoder
            .Initialize(&stream, WICBitmapEncoderNoCache)
            .map_err(e("init"))?;
        let mut frame: Option<IWICBitmapFrameEncode> = None;
        let mut props: Option<IPropertyBag2> = None;
        encoder.CreateNewFrame(&mut frame, &mut props).map_err(e("frame"))?;
        let frame = frame.ok_or("PNG encode: no frame")?;
        frame.Initialize(props.as_ref()).map_err(e("frame init"))?;
        frame.SetSize(w, h).map_err(e("size"))?;
        let mut fmt = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut fmt).map_err(e("format"))?;
        let source = factory
            .CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppBGR, w * 4, bgra)
            .map_err(e("source"))?;
        // WriteSource converts 32bpp BGR to whatever the encoder settled on.
        frame.WriteSource(&source, std::ptr::null()).map_err(e("write"))?;
        frame.Commit().map_err(e("frame commit"))?;
        encoder.Commit().map_err(e("commit"))?;

        let mut stat = STATSTG::default();
        stream.Stat(&mut stat, STATFLAG_NONAME).map_err(e("stat"))?;
        let len = stat.cbSize as usize;
        let hg = GetHGlobalFromStream(&stream).map_err(e("hglobal"))?;
        let ptr = GlobalLock(hg) as *const u8;
        if ptr.is_null() {
            return Err("PNG encode: GlobalLock failed".into());
        }
        let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
        let _ = GlobalUnlock(hg);
        Ok(bytes)
    }
}

/// Copy `bytes` into a movable global block for `SetClipboardData`.
unsafe fn global_from(bytes: &[u8]) -> Result<HGLOBAL, String> {
    let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).map_err(|e| e.to_string())?;
    let ptr = GlobalLock(mem) as *mut u8;
    if ptr.is_null() {
        let _ = GlobalFree(mem);
        return Err("GlobalLock failed".into());
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
    let _ = GlobalUnlock(mem);
    Ok(mem)
}

unsafe fn set_format(format: u32, bytes: &[u8]) -> Result<(), String> {
    let mem = global_from(bytes)?;
    if let Err(err) = SetClipboardData(format, HANDLE(mem.0)) {
        // Ownership only passes to the system on success.
        let _ = GlobalFree(mem);
        return Err(err.to_string());
    }
    Ok(())
}

/// Put an image on the clipboard as CF_DIBV5, CF_DIB and "PNG" (the PNG keeps
/// exact pixels for apps that prefer it — browsers, chat apps, Office).
/// `owner` should be a window of this thread (it may be hidden).
pub fn copy_image(owner: HWND, bgra: &[u8], w: u32, h: u32, png: &[u8]) -> Result<(), String> {
    let dibv5 = build_dib(bgra, w, h, true);
    let dib = build_dib(bgra, w, h, false);
    unsafe {
        let mut opened = false;
        for _ in 0..20 {
            if OpenClipboard(owner).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        if !opened {
            return Err("the clipboard is busy".into());
        }
        let result = (|| {
            EmptyClipboard().map_err(|e| e.to_string())?;
            set_format(CF_DIBV5.0 as u32, &dibv5)?;
            set_format(CF_DIB.0 as u32, &dib)?;
            let png_format = RegisterClipboardFormatW(w!("PNG"));
            if png_format != 0 {
                set_format(png_format, png)?;
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}
