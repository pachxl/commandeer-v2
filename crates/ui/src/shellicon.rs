//! Shell images for `Icon::File` paths, loaded off the UI thread.
//!
//! `IShellItemImageFactory` gives the proper icon for `.lnk`/`.exe`/`.ps1` and
//! a thumbnail for images (scripts use `.png` files as custom icons). The
//! result is converted with WIC to premultiplied BGRA pixels and handed back to
//! the UI thread, which turns it into a D2D bitmap and caches it by path.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};

use windows::core::HSTRING;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_RESIZETOFIT};

/// Premultiplied BGRA image.
#[derive(Clone)]
pub struct Pixels {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

/// Request queue for the loader thread. Results are delivered via `deliver`.
pub struct IconLoader {
    tx: Sender<(PathBuf, u32)>,
}

impl IconLoader {
    /// Start the loader thread. `deliver(path, px, result)` runs on that thread.
    pub fn start(deliver: impl Fn(PathBuf, u32, Option<Pixels>) + Send + 'static) -> Self {
        let (tx, rx) = channel::<(PathBuf, u32)>();
        std::thread::Builder::new()
            .name("commandeer-icons".into())
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                }
                let wic: Option<IWICImagingFactory> =
                    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok() };
                while let Ok((path, px)) = rx.recv() {
                    let result = wic.as_ref().and_then(|w| load(w, &path, px));
                    deliver(path, px, result);
                }
            })
            .expect("spawn icon thread");
        IconLoader { tx }
    }

    pub fn request(&self, path: PathBuf, px: u32) {
        let _ = self.tx.send((path, px));
    }
}

fn load(wic: &IWICImagingFactory, path: &std::path::Path, px: u32) -> Option<Pixels> {
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
        let size = SIZE {
            cx: px as i32,
            cy: px as i32,
        };
        let hbm = item.GetImage(size, SIIGBF_RESIZETOFIT).ok()?;
        let result = (|| {
            let bmp = wic
                .CreateBitmapFromHBITMAP(hbm, None, WICBitmapUsePremultipliedAlpha)
                .ok()?;
            let conv = wic.CreateFormatConverter().ok()?;
            conv.Initialize(
                &bmp,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
            let (mut w, mut h) = (0u32, 0u32);
            conv.GetSize(&mut w, &mut h).ok()?;
            if w == 0 || h == 0 {
                return None;
            }
            let mut data = vec![0u8; (w * h * 4) as usize];
            conv.CopyPixels(std::ptr::null(), w * 4, &mut data).ok()?;
            // Some shell bitmaps carry no alpha at all (every pixel 0): treat as opaque.
            if data.chunks_exact(4).all(|p| p[3] == 0) {
                for p in data.chunks_exact_mut(4) {
                    p[3] = 255;
                }
            }
            Some(Pixels { w, h, data })
        })();
        let _ = DeleteObject(HGDIOBJ(hbm.0));
        result
    }
}
