//! The HUD: a small non-activating toast window shown near the bottom-centre
//! of the active monitor when a toast arrives while the palette is hidden.

use std::time::{Duration, Instant};

use commandeer_core::{Color, ToastKind};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use crate::app::{App, HudState, TIMER_HUD};
use crate::gfx::{Painter, Rect, TextOpts, TextStyle, WindowSurface};
use crate::paint::toast_style;
use crate::style::over;
use crate::window::{self, Effect};

const HUD_H: f32 = 40.0;
const HUD_FONT: f32 = 13.0;
const HUD_MAX_W: f32 = 560.0;
const FADE_IN: f32 = 0.15;
const FADE_OUT: f32 = 0.30;
/// Distance of the HUD's bottom edge from the bottom of the work area.
const BOTTOM_OFFSET: f32 = 96.0;

fn ttl(kind: ToastKind) -> Duration {
    if kind == ToastKind::Error {
        Duration::from_millis(3500)
    } else {
        Duration::from_millis(2000)
    }
}

impl App {
    fn hud_scale(&self, dpi: u32) -> f32 {
        dpi as f32 / 96.0 * self.palette_scale
    }

    fn hud_width(&self, message: &str) -> f32 {
        let tw = self.fx.measure(message, TextStyle::ui(HUD_FONT)).min(HUD_MAX_W - 52.0);
        (tw + 52.0).ceil()
    }

    pub fn show_hud(&mut self, message: String, kind: ToastKind) {
        if self.hud.is_none() {
            match window::create_hud_window() {
                Ok(hwnd) => {
                    self.hud = Some(HudState {
                        hwnd,
                        surface: None,
                        message: String::new(),
                        kind,
                        born: Instant::now(),
                        visible: false,
                        dpi: 96,
                        size: (0, 0),
                    })
                }
                Err(e) => {
                    eprintln!("commandeer-ui: HUD window failed: {e}");
                    return;
                }
            }
        }
        let (work, dpi) = window::cursor_monitor();
        let s = self.hud_scale(dpi);
        let w = (self.hud_width(&message) * s).round() as i32;
        let h = (HUD_H * s).round() as i32;
        let x = work.left + ((work.right - work.left) - w) / 2;
        let y = work.bottom - h - (BOTTOM_OFFSET * s).round() as i32;
        {
            let hud = self.hud.as_mut().unwrap();
            hud.message = message;
            hud.kind = kind;
            hud.born = Instant::now();
            hud.dpi = dpi;
            hud.size = (w, h);
            hud.visible = true;
        }
        self.render_hud();
        let hwnd = self.hud.as_ref().unwrap().hwnd;
        window::queue(Effect::ShowHud { hwnd, x, y, w, h });
        unsafe { SetTimer(self.hwnd, TIMER_HUD, 16, None) };
    }

    pub fn hide_hud(&mut self) {
        if let Some(hud) = &mut self.hud {
            if hud.visible {
                hud.visible = false;
                window::queue(Effect::HideHud(hud.hwnd));
            }
        }
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_HUD);
        }
    }

    pub fn hud_tick(&mut self) {
        let Some(hud) = &self.hud else {
            self.hide_hud();
            return;
        };
        if !hud.visible || hud.born.elapsed() > ttl(hud.kind) + Duration::from_secs_f32(FADE_OUT) {
            self.hide_hud();
            return;
        }
        self.render_hud();
    }

    fn hud_alpha(hud: &HudState) -> f32 {
        let age = hud.born.elapsed().as_secs_f32();
        let life = ttl(hud.kind).as_secs_f32();
        (age / FADE_IN)
            .min(1.0)
            .min(((life + FADE_OUT - age) / FADE_OUT).clamp(0.0, 1.0))
    }

    fn render_hud(&mut self) {
        if let Err(e) = self.render_hud_inner() {
            if crate::gfx::is_device_lost(&e) {
                self.drop_device();
                let _ = self.render_hud_inner();
            }
        }
    }

    fn render_hud_inner(&mut self) -> windows::core::Result<()> {
        self.ensure_device()?;
        let gen = self.device_gen;
        let Some(dpi) = self.hud.as_ref().map(|h| h.dpi) else {
            return Ok(());
        };
        let s = self.hud_scale(dpi);
        let Some(hud) = self.hud.as_mut() else { return Ok(()) };
        let (w, h) = (hud.size.0.max(1) as u32, hud.size.1.max(1) as u32);
        let dev = self.device.as_ref().unwrap();
        if hud.surface.as_ref().is_none_or(|(g, _)| *g != gen) {
            hud.surface = Some((gen, WindowSurface::new(dev, hud.hwnd, w, h)?));
        }
        let (_, mut surface) = hud.surface.take().unwrap();
        let alpha = Self::hud_alpha(hud);
        let (message, kind) = (hud.message.clone(), hud.kind);
        let t = self.theme().clone();
        let result = (|| {
            surface.begin(dev, w, h, s)?;
            let p = Painter {
                dc: &dev.dc,
                fx: &self.fx,
                brush: &dev.brush,
            };
            let lw = w as f32 / s;
            let lh = h as f32 / s;
            let r = Rect::new(0.0, 0.0, lw, lh);
            p.push_layer(alpha, Some((r, lh / 2.0)));
            let bg = over(t.bg_elevated, over(t.bg, Color::rgba(0.0, 0.0, 0.0, 1.0)));
            p.fill_round(r, lh / 2.0, bg);
            p.stroke_round(r.inset(0.5, 0.5), lh / 2.0 - 0.5, t.border_strong, 1.0);
            let (glyph, color) = toast_style(kind, &t);
            p.glyph(glyph, Rect::new(16.0, 0.0, 16.0, lh), 14.0, color);
            let text_color = if kind == ToastKind::Info { t.text } else { color };
            p.text(
                &message,
                Rect::new(38.0, 0.0, lw - 38.0 - 14.0, lh),
                TextStyle::ui(HUD_FONT),
                text_color,
                TextOpts::default(),
            );
            p.pop_layer();
            surface.end(dev)
        })();
        if let Some(hud) = self.hud.as_mut() {
            hud.surface = Some((gen, surface));
        }
        result
    }
}
