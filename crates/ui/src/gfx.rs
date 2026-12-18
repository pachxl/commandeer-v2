//! Direct2D/DirectWrite rendering on a DXGI flip-model swap chain composed
//! with DirectComposition (true per-pixel alpha), plus helpers used by the
//! painters. Everything here lives on the UI thread.
//!
//! Coordinates are "CSS pixels" (v1's px units): the device context DPI is set
//! to `96 * scale` where `scale = monitor DPI / 96 * palette_scale`, so layout
//! code never deals with physical pixels.

use std::collections::HashMap;
use std::mem::ManuallyDrop;

use commandeer_core::Color;
use windows::core::{Interface, Result, HSTRING};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{BOOL, HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

// ── Geometry ────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Rect { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn cx(&self) -> f32 {
        self.x + self.w / 2.0
    }
    pub fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    pub fn inset(&self, dx: f32, dy: f32) -> Rect {
        Rect::new(
            self.x + dx,
            self.y + dy,
            (self.w - 2.0 * dx).max(0.0),
            (self.h - 2.0 * dy).max(0.0),
        )
    }
    /// Inset by (top, right, bottom, left), CSS order.
    pub fn pad(&self, t: f32, r: f32, b: f32, l: f32) -> Rect {
        Rect::new(
            self.x + l,
            self.y + t,
            (self.w - l - r).max(0.0),
            (self.h - t - b).max(0.0),
        )
    }
    pub fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x,
            top: self.y,
            right: self.right(),
            bottom: self.bottom(),
        }
    }
}

pub fn d2d_color(c: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    }
}

// ── Fonts / text styles ─────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Font {
    /// "Segoe UI Variable" (fallback "Segoe UI").
    Ui,
    /// v1's `--font-ui` monospace stack (JetBrains Mono / Fira Code / Consolas).
    Mono,
    /// "Segoe Fluent Icons" (fallback "Segoe MDL2 Assets").
    Icons,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    pub font: Font,
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
}

impl TextStyle {
    pub const fn ui(size: f32) -> Self {
        TextStyle {
            font: Font::Ui,
            size,
            weight: 400,
            italic: false,
        }
    }
    pub const fn mono(size: f32) -> Self {
        TextStyle {
            font: Font::Mono,
            size,
            weight: 400,
            italic: false,
        }
    }
    pub const fn weight(mut self, w: u16) -> Self {
        self.weight = w;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
    End,
}

/// Layout options for a text block.
#[derive(Clone, Copy, Debug)]
pub struct TextOpts {
    pub wrap: bool,
    pub ellipsis: bool,
    pub align: Align,
    pub valign: Align,
    /// Extra line spacing as a multiple of the font size (CSS line-height), 0 = font default.
    pub line_height: f32,
}

impl Default for TextOpts {
    fn default() -> Self {
        TextOpts {
            wrap: false,
            ellipsis: true,
            align: Align::Start,
            valign: Align::Center,
            line_height: 0.0,
        }
    }
}

impl TextOpts {
    pub fn wrapped() -> Self {
        TextOpts {
            wrap: true,
            ellipsis: false,
            valign: Align::Start,
            ..Default::default()
        }
    }
    pub fn align(mut self, a: Align) -> Self {
        self.align = a;
        self
    }
    pub fn valign(mut self, a: Align) -> Self {
        self.valign = a;
        self
    }
    pub fn line_height(mut self, lh: f32) -> Self {
        self.line_height = lh;
        self
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn family_exists(collection: &IDWriteFontCollection, name: &str) -> bool {
    let mut index = 0u32;
    let mut exists = BOOL(0);
    unsafe {
        collection
            .FindFamilyName(&HSTRING::from(name), &mut index, &mut exists)
            .is_ok()
            && exists.as_bool()
    }
}

/// Device-independent factories + resolved font family names.
pub struct Factories {
    pub d2d: ID2D1Factory1,
    pub dwrite: IDWriteFactory,
    pub wic: IWICImagingFactory,
    families: HashMap<Font, HSTRING>,
    formats: std::cell::RefCell<HashMap<(Font, u32, u16, bool), IDWriteTextFormat>>,
}

impl Factories {
    pub fn new() -> Result<Self> {
        unsafe {
            let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let mut collection = None;
            dwrite.GetSystemFontCollection(&mut collection, false)?;
            let pick = |cands: &[&str]| -> HSTRING {
                if let Some(c) = &collection {
                    for name in cands {
                        if family_exists(c, name) {
                            return HSTRING::from(*name);
                        }
                    }
                }
                HSTRING::from(*cands.last().unwrap())
            };
            let mut families = HashMap::new();
            families.insert(
                Font::Ui,
                pick(&["Segoe UI Variable Text", "Segoe UI Variable", "Segoe UI"]),
            );
            families.insert(Font::Mono, pick(&["JetBrains Mono", "Fira Code", "Consolas"]));
            families.insert(Font::Icons, pick(&["Segoe Fluent Icons", "Segoe MDL2 Assets"]));
            Ok(Factories {
                d2d,
                dwrite,
                wic,
                families,
                formats: Default::default(),
            })
        }
    }

    pub fn format(&self, style: TextStyle) -> Result<IDWriteTextFormat> {
        let key = (style.font, (style.size * 100.0) as u32, style.weight, style.italic);
        if let Some(f) = self.formats.borrow().get(&key) {
            return Ok(f.clone());
        }
        let f = unsafe {
            self.dwrite.CreateTextFormat(
                &self.families[&style.font],
                None,
                DWRITE_FONT_WEIGHT(style.weight as i32),
                if style.italic {
                    DWRITE_FONT_STYLE_ITALIC
                } else {
                    DWRITE_FONT_STYLE_NORMAL
                },
                DWRITE_FONT_STRETCH_NORMAL,
                style.size,
                &HSTRING::from("en-us"),
            )?
        };
        self.formats.borrow_mut().insert(key, f.clone());
        Ok(f)
    }

    /// Build a text layout constrained to `max_w` × `max_h`.
    pub fn layout(&self, text: &str, style: TextStyle, max_w: f32, max_h: f32, opts: TextOpts) -> Result<TextLayout> {
        let format = self.format(style)?;
        let w = wide(text);
        unsafe {
            let layout = self
                .dwrite
                .CreateTextLayout(&w, &format, max_w.max(0.0), max_h.max(0.0))?;
            layout.SetWordWrapping(if opts.wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            })?;
            if opts.ellipsis {
                let sign = self.dwrite.CreateEllipsisTrimmingSign(&format)?;
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                layout.SetTrimming(&trimming, &sign)?;
            }
            layout.SetTextAlignment(match opts.align {
                Align::Start => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::End => DWRITE_TEXT_ALIGNMENT_TRAILING,
            })?;
            layout.SetParagraphAlignment(match opts.valign {
                Align::Start => DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                Align::Center => DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                Align::End => DWRITE_PARAGRAPH_ALIGNMENT_FAR,
            })?;
            if opts.line_height > 0.0 {
                let lh = opts.line_height * style.size;
                layout.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, lh, lh * 0.8)?;
            }
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            Ok(TextLayout {
                layout,
                width: m.widthIncludingTrailingWhitespace,
                height: m.height,
            })
        }
    }

    /// Width of `text` on a single line.
    pub fn measure(&self, text: &str, style: TextStyle) -> f32 {
        self.layout(
            text,
            style,
            100_000.0,
            1000.0,
            TextOpts {
                ellipsis: false,
                ..Default::default()
            },
        )
        .map(|l| l.width)
        .unwrap_or(0.0)
    }
}

pub struct TextLayout {
    pub layout: IDWriteTextLayout,
    pub width: f32,
    pub height: f32,
}

impl TextLayout {
    /// Refresh `width`/`height` after formatting changes (font/weight ranges re-wrap).
    pub fn remeasure(&mut self) {
        let mut m = DWRITE_TEXT_METRICS::default();
        if unsafe { self.layout.GetMetrics(&mut m) }.is_ok() {
            self.width = m.widthIncludingTrailingWhitespace;
            self.height = m.height;
        }
    }

    /// Colour/weight a UTF-16 range (used for match highlighting).
    pub fn highlight(&self, start: u32, len: u32, brush: &ID2D1SolidColorBrush, weight: Option<u16>) {
        let range = DWRITE_TEXT_RANGE {
            startPosition: start,
            length: len,
        };
        unsafe {
            let _ = self.layout.SetDrawingEffect(brush, range);
            if let Some(w) = weight {
                let _ = self.layout.SetFontWeight(DWRITE_FONT_WEIGHT(w as i32), range);
            }
        }
    }

    pub fn set_font(&self, start: u32, len: u32, family: &HSTRING) {
        let range = DWRITE_TEXT_RANGE {
            startPosition: start,
            length: len,
        };
        unsafe {
            let _ = self.layout.SetFontFamilyName(family, range);
        }
    }

    pub fn set_weight(&self, start: u32, len: u32, w: u16) {
        let range = DWRITE_TEXT_RANGE {
            startPosition: start,
            length: len,
        };
        unsafe {
            let _ = self.layout.SetFontWeight(DWRITE_FONT_WEIGHT(w as i32), range);
        }
    }

    pub fn set_italic(&self, start: u32, len: u32) {
        let range = DWRITE_TEXT_RANGE {
            startPosition: start,
            length: len,
        };
        unsafe {
            let _ = self.layout.SetFontStyle(DWRITE_FONT_STYLE_ITALIC, range);
        }
    }

    /// Caret x/y/height for UTF-16 position `pos` (layout-relative).
    pub fn caret_pos(&self, pos: u32) -> (f32, f32, f32) {
        let (mut x, mut y) = (0.0f32, 0.0f32);
        let mut m = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            if self
                .layout
                .HitTestTextPosition(pos, false, &mut x, &mut y, &mut m)
                .is_ok()
            {
                return (x, m.top, m.height);
            }
        }
        (0.0, 0.0, self.height)
    }

    /// UTF-16 position nearest to a layout-relative point.
    pub fn hit(&self, x: f32, y: f32) -> u32 {
        let mut trailing = BOOL(0);
        let mut inside = BOOL(0);
        let mut m = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            if self
                .layout
                .HitTestPoint(x, y, &mut trailing, &mut inside, &mut m)
                .is_ok()
            {
                return m.textPosition + if trailing.as_bool() { m.length } else { 0 };
            }
        }
        0
    }

    /// Selection rectangles (layout-relative) for a UTF-16 range.
    pub fn range_rects(&self, start: u32, len: u32) -> Vec<Rect> {
        if len == 0 {
            return Vec::new();
        }
        unsafe {
            let mut count = 0u32;
            let _ = self.layout.HitTestTextRange(start, len, 0.0, 0.0, None, &mut count);
            if count == 0 {
                return Vec::new();
            }
            let mut buf = vec![DWRITE_HIT_TEST_METRICS::default(); count as usize];
            if self
                .layout
                .HitTestTextRange(start, len, 0.0, 0.0, Some(&mut buf), &mut count)
                .is_err()
            {
                return Vec::new();
            }
            buf.iter()
                .take(count as usize)
                .map(|m| Rect::new(m.left, m.top, m.width, m.height))
                .collect()
        }
    }
}

// ── Device + window surfaces ────────────────────────────────────────────────

/// D3D/D2D/DComp device objects. Recreated wholesale after device loss.
pub struct Device {
    pub d3d: ID3D11Device,
    pub dxgi_factory: IDXGIFactory2,
    pub dc: ID2D1DeviceContext,
    pub dcomp: IDCompositionDevice,
    pub brush: ID2D1SolidColorBrush,
}

impl Device {
    pub fn new(fx: &Factories) -> Result<Device> {
        unsafe {
            let mut d3d = None;
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            let hw = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            );
            if hw.is_err() {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    HMODULE::default(),
                    flags,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut d3d),
                    None,
                    None,
                )?;
            }
            let d3d = d3d.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
            let dxgi: IDXGIDevice = d3d.cast()?;
            let d2d_device = fx.d2d.CreateDevice(&dxgi)?;
            let dc = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let dxgi_factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let brush = dc.CreateSolidColorBrush(&d2d_color(Color::rgba(0.0, 0.0, 0.0, 1.0)), None)?;
            Ok(Device {
                d3d,
                dxgi_factory,
                dc,
                dcomp,
                brush,
            })
        }
    }

    pub fn is_lost(&self) -> bool {
        unsafe { self.d3d.GetDeviceRemovedReason().is_err() }
    }
}

const D2DERR_RECREATE_TARGET: windows::core::HRESULT = windows::core::HRESULT(0x8899_000C_u32 as i32);

/// Is this error a "recreate the device" signal?
pub fn is_device_lost(e: &windows::core::Error) -> bool {
    let c = e.code();
    c == D2DERR_RECREATE_TARGET || c == DXGI_ERROR_DEVICE_REMOVED || c == DXGI_ERROR_DEVICE_RESET
}

/// Swap chain + composition target for one window.
pub struct WindowSurface {
    swapchain: IDXGISwapChain1,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    size: (u32, u32),
}

impl WindowSurface {
    pub fn new(dev: &Device, hwnd: HWND, w: u32, h: u32) -> Result<Self> {
        unsafe {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w.max(1),
                Height: h.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: BOOL(0),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swapchain = dev.dxgi_factory.CreateSwapChainForComposition(&dev.d3d, &desc, None)?;
            let target = dev.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = dev.dcomp.CreateVisual()?;
            visual.SetContent(&swapchain)?;
            target.SetRoot(&visual)?;
            dev.dcomp.Commit()?;
            Ok(WindowSurface {
                swapchain,
                _target: target,
                _visual: visual,
                size: (w.max(1), h.max(1)),
            })
        }
    }

    /// Start drawing a frame of `w`×`h` physical pixels at `scale` (DIP→px).
    pub fn begin(&mut self, dev: &Device, w: u32, h: u32, scale: f32) -> Result<()> {
        let (w, h) = (w.max(1), h.max(1));
        unsafe {
            if self.size != (w, h) {
                dev.dc.SetTarget(None);
                self.swapchain
                    .ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
                self.size = (w, h);
            }
            let surface: IDXGISurface = self.swapchain.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0 * scale,
                dpiY: 96.0 * scale,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: ManuallyDrop::new(None),
            };
            let bitmap = dev.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
            dev.dc.SetTarget(&bitmap);
            dev.dc.SetDpi(96.0 * scale, 96.0 * scale);
            dev.dc.BeginDraw();
            dev.dc.SetTransform(&Matrix3x2::identity());
            dev.dc.Clear(Some(&d2d_color(Color::rgba(0.0, 0.0, 0.0, 0.0))));
        }
        Ok(())
    }

    pub fn end(&mut self, dev: &Device) -> Result<()> {
        unsafe {
            let r = dev.dc.EndDraw(None, None);
            dev.dc.SetTarget(None);
            r?;
            self.swapchain.Present(1, DXGI_PRESENT(0)).ok()?;
            dev.dcomp.Commit()?;
        }
        Ok(())
    }
}

// ── Offscreen rendering (screenshots) ───────────────────────────────────────

/// Render into an offscreen bitmap and return straight-alpha BGRA rows.
pub fn render_offscreen(
    dev: &Device,
    w: u32,
    h: u32,
    scale: f32,
    draw: impl FnOnce(&ID2D1DeviceContext),
) -> Result<Vec<u8>> {
    unsafe {
        let fmt = D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        };
        let size = D2D_SIZE_U { width: w, height: h };
        let target_props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: fmt,
            dpiX: 96.0 * scale,
            dpiY: 96.0 * scale,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            colorContext: ManuallyDrop::new(None),
        };
        let target = dev.dc.CreateBitmap(size, None, 0, &target_props)?;
        dev.dc.SetTarget(&target);
        dev.dc.SetDpi(96.0 * scale, 96.0 * scale);
        dev.dc.BeginDraw();
        dev.dc.SetTransform(&Matrix3x2::identity());
        dev.dc.Clear(Some(&d2d_color(Color::rgba(0.0, 0.0, 0.0, 0.0))));
        draw(&dev.dc);
        let r = dev.dc.EndDraw(None, None);
        dev.dc.SetTarget(None);
        r?;
        let read_props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: fmt,
            dpiX: 96.0 * scale,
            dpiY: 96.0 * scale,
            bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            colorContext: ManuallyDrop::new(None),
        };
        let read = dev.dc.CreateBitmap(size, None, 0, &read_props)?;
        read.CopyFromBitmap(None, &target, None)?;
        let mapped = read.Map(D2D1_MAP_OPTIONS_READ)?;
        let mut out = vec![0u8; (w * h * 4) as usize];
        for row in 0..h as usize {
            let src = std::slice::from_raw_parts(mapped.bits.add(row * mapped.pitch as usize), w as usize * 4);
            out[row * w as usize * 4..(row + 1) * w as usize * 4].copy_from_slice(src);
        }
        read.Unmap()?;
        // Un-premultiply for PNG.
        for px in out.chunks_exact_mut(4) {
            let a = px[3] as f32 / 255.0;
            if a > 0.0 && a < 1.0 {
                for c in &mut px[..3] {
                    *c = ((*c as f32 / a).round()).min(255.0) as u8;
                }
            }
        }
        Ok(out)
    }
}

/// Encode straight-alpha BGRA pixels as PNG.
pub fn save_png(fx: &Factories, path: &std::path::Path, w: u32, h: u32, bgra: &[u8]) -> Result<()> {
    unsafe {
        let stream = fx.wic.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(path.as_os_str()), 0x4000_0000 /* GENERIC_WRITE */)?;
        let encoder = fx.wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
        frame.Initialize(None)?;
        frame.SetSize(w, h)?;
        let mut format = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut format)?;
        frame.WritePixels(h, w * 4, bgra)?;
        frame.Commit()?;
        encoder.Commit()?;
    }
    Ok(())
}

/// Create a D2D bitmap from premultiplied BGRA pixels.
pub fn bitmap_from_pixels(dev: &Device, w: u32, h: u32, bgra: &[u8]) -> Result<ID2D1Bitmap1> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: ManuallyDrop::new(None),
    };
    unsafe {
        dev.dc.CreateBitmap(
            D2D_SIZE_U { width: w, height: h },
            Some(bgra.as_ptr() as *const _),
            w * 4,
            &props,
        )
    }
}

// ── Painter ─────────────────────────────────────────────────────────────────

/// Thin drawing helper over a device context; all coordinates in DIPs.
pub struct Painter<'a> {
    pub dc: &'a ID2D1DeviceContext,
    pub fx: &'a Factories,
    pub brush: &'a ID2D1SolidColorBrush,
}

impl<'a> Painter<'a> {
    fn set(&self, c: Color) {
        unsafe { self.brush.SetColor(&d2d_color(c)) }
    }

    /// A separate brush (for highlight ranges inside a layout).
    pub fn new_brush(&self, c: Color) -> Option<ID2D1SolidColorBrush> {
        unsafe { self.dc.CreateSolidColorBrush(&d2d_color(c), None).ok() }
    }

    pub fn fill(&self, r: Rect, c: Color) {
        if c.a <= 0.0 {
            return;
        }
        self.set(c);
        unsafe { self.dc.FillRectangle(&r.d2d(), self.brush) }
    }

    pub fn fill_round(&self, r: Rect, radius: f32, c: Color) {
        if c.a <= 0.0 || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        self.set(c);
        let rr = D2D1_ROUNDED_RECT {
            rect: r.d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe { self.dc.FillRoundedRectangle(&rr, self.brush) }
    }

    /// Stroke a rounded rect with the stroke centred half a pixel inside `r`.
    pub fn stroke_round(&self, r: Rect, radius: f32, c: Color, width: f32) {
        if c.a <= 0.0 {
            return;
        }
        self.set(c);
        let r = r.inset(width / 2.0, width / 2.0);
        let rr = D2D1_ROUNDED_RECT {
            rect: r.d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe { self.dc.DrawRoundedRectangle(&rr, self.brush, width, None) }
    }

    /// 1px horizontal divider along the top edge of `r`.
    pub fn hline(&self, x0: f32, x1: f32, y: f32, c: Color) {
        self.fill(Rect::new(x0, y, x1 - x0, 1.0), c);
    }

    pub fn circle(&self, cx: f32, cy: f32, r: f32, c: Color) {
        self.set(c);
        let e = D2D1_ELLIPSE {
            point: D2D_POINT_2F { x: cx, y: cy },
            radiusX: r,
            radiusY: r,
        };
        unsafe { self.dc.FillEllipse(&e, self.brush) }
    }

    pub fn arc_spinner(&self, cx: f32, cy: f32, r: f32, angle: f32, c: Color, width: f32) {
        // A 270° arc built from a path geometry, rotated by `angle` radians.
        unsafe {
            let Ok(path) = self.fx.d2d.CreatePathGeometry() else {
                return;
            };
            let Ok(sink) = path.Open() else { return };
            let start = D2D_POINT_2F {
                x: cx + r * angle.cos(),
                y: cy + r * angle.sin(),
            };
            let end_a = angle + std::f32::consts::PI * 1.5;
            let end = D2D_POINT_2F {
                x: cx + r * end_a.cos(),
                y: cy + r * end_a.sin(),
            };
            sink.BeginFigure(start, D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: end,
                size: D2D_SIZE_F { width: r, height: r },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_LARGE,
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            let _ = sink.Close();
            self.set(c);
            let props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                ..Default::default()
            };
            let factory: &ID2D1Factory = &self.fx.d2d;
            let style = factory.CreateStrokeStyle(&props, None).ok();
            self.dc.DrawGeometry(&path, self.brush, width, style.as_ref());
        }
    }

    /// Lay out and draw `text` inside `r`. Returns the layout for further use.
    pub fn text(&self, text: &str, r: Rect, style: TextStyle, c: Color, opts: TextOpts) -> Option<TextLayout> {
        if text.is_empty() || r.w <= 0.0 {
            return None;
        }
        let l = self.fx.layout(text, style, r.w, r.h, opts).ok()?;
        self.draw_layout(&l, r.x, r.y, c);
        Some(l)
    }

    pub fn draw_layout(&self, l: &TextLayout, x: f32, y: f32, c: Color) {
        self.set(c);
        unsafe {
            self.dc.DrawTextLayout(
                D2D_POINT_2F { x, y },
                &l.layout,
                self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            )
        }
    }

    /// Draw an icon-font glyph centred in `r` at `size` DIPs.
    pub fn glyph(&self, ch: char, r: Rect, size: f32, c: Color) {
        let style = TextStyle {
            font: Font::Icons,
            size,
            weight: 400,
            italic: false,
        };
        let mut buf = [0u8; 4];
        let opts = TextOpts {
            ellipsis: false,
            align: Align::Center,
            valign: Align::Center,
            ..Default::default()
        };
        if let Ok(l) = self.fx.layout(
            ch.encode_utf8(&mut buf),
            style,
            r.w.max(size * 2.0),
            r.h.max(size * 2.0),
            opts,
        ) {
            // Centre a box of at least 2×size on r's centre so glyph overhang isn't clipped.
            let bw = r.w.max(size * 2.0);
            let bh = r.h.max(size * 2.0);
            self.set(c);
            unsafe {
                self.dc.DrawTextLayout(
                    D2D_POINT_2F {
                        x: r.cx() - bw / 2.0,
                        y: r.cy() - bh / 2.0,
                    },
                    &l.layout,
                    self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                )
            }
        }
    }

    /// Draw a bitmap fitted (aspect preserved) and centred in `r`.
    pub fn bitmap_fit(&self, bmp: &ID2D1Bitmap1, r: Rect, opacity: f32) {
        unsafe {
            let px = bmp.GetPixelSize();
            if px.width == 0 || px.height == 0 {
                return;
            }
            let (bw, bh) = (px.width as f32, px.height as f32);
            let s = (r.w / bw).min(r.h / bh);
            let (w, h) = (bw * s, bh * s);
            let dst = Rect::new(r.cx() - w / 2.0, r.cy() - h / 2.0, w, h);
            self.dc.DrawBitmap(
                bmp,
                Some(&dst.d2d()),
                opacity,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                None,
                None,
            );
        }
    }

    pub fn push_clip(&self, r: Rect) {
        unsafe { self.dc.PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) }
    }

    pub fn pop_clip(&self) {
        unsafe { self.dc.PopAxisAlignedClip() }
    }

    /// Push a layer with overall `opacity` and an optional rounded-rect mask.
    pub fn push_layer(&self, opacity: f32, mask: Option<(Rect, f32)>) {
        unsafe {
            let geom: Option<ID2D1Geometry> = mask.and_then(|(r, radius)| {
                self.fx
                    .d2d
                    .CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT {
                        rect: r.d2d(),
                        radiusX: radius,
                        radiusY: radius,
                    })
                    .ok()
                    .and_then(|g| g.cast().ok())
            });
            let params = D2D1_LAYER_PARAMETERS1 {
                contentBounds: D2D_RECT_F {
                    left: -1e6,
                    top: -1e6,
                    right: 1e6,
                    bottom: 1e6,
                },
                geometricMask: ManuallyDrop::new(geom),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity,
                opacityBrush: ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            self.dc.PushLayer(&params, None);
            // The context holds its own reference; release ours.
            let _ = ManuallyDrop::into_inner(params.geometricMask);
        }
    }

    pub fn pop_layer(&self) {
        unsafe { self.dc.PopLayer() }
    }
}

/// The resolved family name for a font (for per-range font switches).
pub fn family(fx: &Factories, f: Font) -> HSTRING {
    fx.families[&f].clone()
}
