//! Layout (heights of every region, used to size the window) and drawing of
//! the palette. Painting is a pure function of `&App`; hit regions and icon
//! requests are returned in a [`PaintOut`].

use std::time::Instant;

use commandeer_core::{Color, FieldKind, Icon, Item, PanelData, StepKind, Theme, ToastKind, Tone};
use windows::Win32::Graphics::Direct2D::{ID2D1DeviceContext, ID2D1SolidColorBrush};

use crate::app::{action_label, App, Body, Drag, Hit, PaintOut, Row, BUSY_GRACE};
use crate::gfx::{Align, Font, Painter, Rect, TextLayout, TextOpts, TextStyle};
use crate::icons;
use crate::markdown::{self, Block, Span};
use crate::style::*;

/// What fills the body region.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BodyView {
    List { detail: bool, content_h: f32 },
    Grid { cols: u32, detail: bool, content_h: f32 },
    Loading,
    Empty,
    Form { content_h: f32 },
    Hotkey,
    Mixer { content_h: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TopBar {
    Search,
    Slider,
    Header,
}

pub struct Layout {
    pub height: f32,
    pub top: Option<(Rect, TopBar)>,
    pub error: Option<(Rect, String)>,
    pub body: Option<(Rect, BodyView)>,
    pub panels: Vec<(usize, Rect)>,
    pub footer: Rect,
}

/// Where the editable text of a box is drawn (for mouse → caret mapping).
#[derive(Clone, Debug)]
pub struct TextBox {
    pub hit: Hit,
    pub origin: (f32, f32),
    pub text: String,
    pub style: TextStyle,
    /// Wrap width for multi-line fields.
    pub wrap: Option<f32>,
    pub password: bool,
}

const CHIP_FONT: f32 = 12.0;
const CHIP_MAX_W: f32 = 150.0;

fn caret_on(app: &App) -> bool {
    (app.caret_epoch.elapsed().as_millis() / 530).is_multiple_of(2)
}

/// UTF-16 index of char index `ci` in `s`.
fn u16_of_char(s: &str, ci: usize) -> u32 {
    s.chars().take(ci).map(|c| c.len_utf16() as u32).sum()
}

impl App {
    // ── Layout ─────────────────────────────────────────────────────────────

    pub fn layout(&self) -> Layout {
        let w = WIDTH;
        let top = self.nav.top();
        let mut y = 0.0;
        let bar = match &top.body {
            Body::Root | Body::List { .. } | Body::Input => TopBar::Search,
            Body::Slider { .. } => TopBar::Slider,
            _ => TopBar::Header,
        };
        let top_rect = Rect::new(0.0, y, w, SEARCH_H);
        y += SEARCH_H + 1.0;

        let level_error = match &top.body {
            Body::List { error: Some(e), .. } | Body::SliderList { error: Some(e), .. } => Some(e.clone()),
            _ => None,
        };
        let mut error = None;
        if let Some(e) = level_error {
            error = Some((Rect::new(0.0, y, w, STATE_H), e));
            y += STATE_H + 1.0;
        }

        let mut body = None;
        match &top.body {
            Body::Root | Body::List { .. } => {
                if self.rows.is_empty() {
                    if self.is_loading() {
                        body = Some((Rect::new(0.0, y, w, STATE_H), BodyView::Loading));
                        y += STATE_H + 1.0;
                    } else if error.is_none() && (!top.query.is_empty() || self.nav.depth() > 0) {
                        body = Some((Rect::new(0.0, y, w, STATE_H), BodyView::Empty));
                        y += STATE_H + 1.0;
                    }
                } else {
                    let detail_item = self.selected_detail_item();
                    let detail_h = detail_item
                        .map(|i| self.detail_height(i, w * DETAIL_FRACTION))
                        .unwrap_or(0.0);
                    let (view, content_h) = match top.grid() {
                        Some(cols) => {
                            let rows = self.rows.len().div_ceil(cols as usize) as f32;
                            let ch = GRID_PAD_Y * 2.0 + rows * GRID_CELL_H + (rows - 1.0).max(0.0) * GRID_GAP;
                            (
                                BodyView::Grid {
                                    cols,
                                    detail: detail_item.is_some(),
                                    content_h: ch,
                                },
                                ch,
                            )
                        }
                        None => {
                            let ch = LIST_PAD_Y * 2.0 + self.rows.len() as f32 * ROW_H;
                            (
                                BodyView::List {
                                    detail: detail_item.is_some(),
                                    content_h: ch,
                                },
                                ch,
                            )
                        }
                    };
                    let h = content_h.max(detail_h).min(LIST_MAX_H);
                    body = Some((Rect::new(0.0, y, w, h), view));
                    y += h;
                }
            }
            Body::Form { .. } => {
                let ch = self.form_content_height();
                let h = ch.min(FORM_MAX_H);
                body = Some((Rect::new(0.0, y, w, h), BodyView::Form { content_h: ch }));
                y += h;
            }
            Body::Hotkey { .. } => {
                body = Some((Rect::new(0.0, y, w, HOTKEY_BODY_H), BodyView::Hotkey));
                y += HOTKEY_BODY_H;
            }
            Body::SliderList { rows, loading, .. } => {
                if rows.is_empty() {
                    let view = if *loading { BodyView::Loading } else { BodyView::Empty };
                    body = Some((Rect::new(0.0, y, w, STATE_H), view));
                    y += STATE_H + 1.0;
                } else {
                    let ch = 14.0 + rows.len() as f32 * (MIXER_ROW_H + 2.0);
                    let h = ch.min(MIXER_MAX_H);
                    body = Some((Rect::new(0.0, y, w, h), BodyView::Mixer { content_h: ch }));
                    y += h;
                }
            }
            Body::Input | Body::Slider { .. } => {}
        }

        let mut panels = Vec::new();
        for (i, st) in self.panel_states.iter().enumerate() {
            if !st.enabled {
                continue;
            }
            let h = panel_height(st.data.as_ref());
            y += 1.0;
            panels.push((i, Rect::new(0.0, y, w, h)));
            y += h;
        }

        y += 1.0;
        let footer = Rect::new(0.0, y, w, FOOTER_H);
        y += FOOTER_H;
        if self.confirm.is_some() {
            y = y.max(210.0);
        }
        if let Body::Form {
            dropdown: Some((fi, _)),
            ..
        } = &top.body
        {
            // Make room for an open dropdown near the bottom.
            if let Some(StepKind::Form { fields, .. }) = top.step.as_ref().map(|s| &s.kind) {
                if let Some(FieldKind::Dropdown(opts)) = fields.get(*fi).map(|f| &f.kind) {
                    let need = self.form_field_y(*fi) + FIELD_H + 6.0 + opts.len().min(8) as f32 * 26.0 + 10.0;
                    y = y.max(SEARCH_H + 1.0 + need);
                }
            }
        }
        Layout {
            height: y.ceil(),
            top: Some((top_rect, bar)),
            error,
            body,
            panels,
            footer,
        }
    }

    pub fn selected_row(&self) -> Option<&Row> {
        self.rows.get(self.nav.top().selected)
    }

    fn selected_detail_item(&self) -> Option<&Item> {
        let row = self.selected_row()?;
        let i = &*row.item;
        (!i.metadata.is_empty() || i.detail.as_deref().is_some_and(|d| !d.trim().is_empty())).then_some(i)
    }

    /// Visible height of the list/grid viewport (for paging and reveal).
    pub fn list_viewport(&self) -> f32 {
        match self.layout().body {
            Some((r, BodyView::List { .. } | BodyView::Grid { .. } | BodyView::Mixer { .. })) => r.h,
            Some((r, BodyView::Form { .. })) => r.h,
            _ => 0.0,
        }
    }

    /// Clamp the top level's scroll into range.
    pub fn clamp_scroll(&mut self) {
        let lay = self.layout();
        let max = match lay.body {
            Some((r, BodyView::List { content_h, .. }))
            | Some((r, BodyView::Grid { content_h, .. }))
            | Some((r, BodyView::Mixer { content_h }))
            | Some((r, BodyView::Form { content_h })) => (content_h - r.h).max(0.0),
            _ => 0.0,
        };
        let top = self.nav.top_mut();
        top.scroll = top.scroll.clamp(0.0, max);
        if let Body::Form { scroll, .. } = &mut top.body {
            *scroll = scroll.clamp(0.0, max);
        }
    }

    /// Scroll so the selected row/cell is fully visible.
    pub fn reveal_selection(&mut self) {
        let lay = self.layout();
        let top = self.nav.top();
        let (item_top, item_h, view_h) = match lay.body {
            Some((r, BodyView::List { .. })) => (LIST_PAD_Y + top.selected as f32 * ROW_H, ROW_H, r.h),
            Some((r, BodyView::Grid { cols, .. })) => {
                let row = (top.selected / cols.max(1) as usize) as f32;
                (GRID_PAD_Y + row * (GRID_CELL_H + GRID_GAP), GRID_CELL_H, r.h)
            }
            Some((r, BodyView::Mixer { .. })) => (7.0 + top.selected as f32 * (MIXER_ROW_H + 2.0), MIXER_ROW_H, r.h),
            _ => return,
        };
        let top = self.nav.top_mut();
        let pad = if item_top <= LIST_PAD_Y + 0.5 { item_top } else { 0.0 };
        if item_top - pad < top.scroll {
            top.scroll = item_top - pad;
        } else if item_top + item_h > top.scroll + view_h {
            top.scroll = item_top + item_h - view_h + LIST_PAD_Y;
        }
        self.clamp_scroll();
        self.dirty_mark();
    }

    pub fn dirty_mark(&mut self) {
        self.invalidate();
    }

    // ── Paint entry ────────────────────────────────────────────────────────

    /// Draw the palette. `frame = Some((margin, backdrop))` is the offscreen
    /// screenshot mode (already translated by the caller; draws a DWM-like border).
    pub fn paint(
        &self,
        dc: &ID2D1DeviceContext,
        brush: &ID2D1SolidColorBrush,
        frame: Option<(f32, Option<Color>)>,
    ) -> PaintOut {
        let mut out = PaintOut::default();
        let p = Painter {
            dc,
            fx: &self.fx,
            brush,
        };
        let lay = self.layout();
        let t = self.theme().clone();
        let full = Rect::new(0.0, 0.0, WIDTH, lay.height);

        if let Some((margin, backdrop)) = frame {
            if let Some(bg) = backdrop {
                p.fill(
                    Rect::new(-margin, -margin, WIDTH + margin * 2.0, lay.height + margin * 2.0),
                    bg,
                );
            }
            unsafe {
                dc.SetTransform(&windows::Foundation::Numerics::Matrix3x2::translation(margin, margin));
            }
            p.push_layer(1.0, Some((full, WINDOW_RADIUS)));
        }
        p.push_layer((1.0 - self.transparency).clamp(0.1, 1.0), None);
        // Theme backgrounds are translucent (v1 drew them over Acrylic); without
        // a system backdrop keep them near-opaque so text stays readable.
        let bg = if self.backdrop || frame.is_some() {
            t.bg
        } else {
            t.bg.with_alpha(1.0)
        };
        p.fill(full, bg);

        if let Some((r, bar)) = lay.top {
            match bar {
                TopBar::Search => self.paint_search(&p, &t, r, &mut out),
                TopBar::Slider => self.paint_slider_bar(&p, &t, r, &mut out),
                TopBar::Header => self.paint_header_bar(&p, &t, r),
            }
            p.hline(0.0, WIDTH, r.bottom(), t.border);
        }
        if let Some((r, msg)) = &lay.error {
            self.paint_state(&p, &t, *r, StateKind::Error, "Something went wrong", msg);
        }
        if let Some((r, view)) = lay.body {
            match view {
                BodyView::List { detail, content_h } => {
                    self.paint_list(&p, &t, r, detail, content_h, &mut out);
                }
                BodyView::Grid {
                    cols,
                    detail,
                    content_h,
                } => self.paint_grid(&p, &t, r, cols, detail, content_h, &mut out),
                BodyView::Loading => {
                    let title = match self.nav.top().step.as_ref() {
                        Some(s) => format!("Loading {}…", s.title),
                        None => "Loading commands…".to_string(),
                    };
                    self.paint_state(&p, &t, r, StateKind::Loading, &title, "This may take a moment.");
                }
                BodyView::Empty => {
                    let q = self.nav.top().query.text().trim().to_string();
                    let (title, msg) = if matches!(self.nav.top().body, Body::SliderList { .. }) {
                        (
                            "Nothing to adjust".to_string(),
                            "Nothing is available right now.".to_string(),
                        )
                    } else if q.is_empty() {
                        (
                            "Nothing here yet".to_string(),
                            "Go back to choose another command.".to_string(),
                        )
                    } else {
                        (
                            format!("No results for “{q}”"),
                            "Try fewer or different words.".to_string(),
                        )
                    };
                    self.paint_state(&p, &t, r, StateKind::Empty, &title, &msg);
                }
                BodyView::Form { content_h } => self.paint_form(&p, &t, r, content_h, &mut out),
                BodyView::Hotkey => self.paint_hotkey(&p, &t, r),
                BodyView::Mixer { content_h } => self.paint_mixer(&p, &t, r, content_h, &mut out),
            }
        }
        for (i, r) in &lay.panels {
            p.hline(0.0, WIDTH, r.y - 1.0, t.border);
            self.paint_panel(&p, &t, *i, *r);
        }
        p.hline(0.0, WIDTH, lay.footer.y - 1.0, t.border);
        self.paint_footer(&p, &t, lay.footer, &mut out);

        // Overlays.
        self.paint_dropdown(&p, &t, &mut out);
        if self.confirm.is_some() {
            self.paint_confirm(&p, &t, full, &mut out);
        }
        self.paint_toasts(&p, &t, lay.footer.y);

        p.pop_layer();
        if frame.is_some() {
            p.pop_layer();
            // DWM draws a 1px border around the real window; mimic it.
            p.stroke_round(
                full,
                WINDOW_RADIUS,
                over(t.border_strong, over(t.bg, Color::rgba(0.0, 0.0, 0.0, 1.0))),
                1.0,
            );
        }
        out
    }

    // ── Icons ──────────────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    fn paint_icon(&self, p: &Painter, icon: &Icon, r: Rect, glyph: f32, color: Color, out: &mut PaintOut) {
        match icon {
            Icon::None => {}
            Icon::Named(n) => p.glyph(icons::glyph(n), r, glyph, color),
            Icon::Swatch(c) => {
                let s = r.inset(1.0, 1.0);
                p.fill_round(s, 4.0, *c);
                p.stroke_round(s, 4.0, Color::rgba(0.5, 0.5, 0.5, 0.35), 1.0);
            }
            Icon::File(path) => {
                let px = (r.w * self.scale()).round().max(16.0) as u32;
                match self.file_bitmap(path, px, out) {
                    Some(b) => p.bitmap_fit(&b, r, 1.0),
                    None => {
                        // Placeholder while loading (or if the shell has nothing).
                        let failed = self.pixels.get(&(path.clone(), px)).is_some_and(|p| p.is_none());
                        let ch = if failed { icons::glyph("file") } else { ' ' };
                        if ch != ' ' {
                            p.glyph(ch, r, glyph, color);
                        }
                    }
                }
            }
        }
    }

    // ── Top bars ───────────────────────────────────────────────────────────

    /// Breadcrumb chips for pushed steps; returns the x after the last chip.
    fn paint_chips(&self, p: &Painter, t: &Theme, x: f32, cy: f32, max_w: f32, out: &mut PaintOut) -> f32 {
        let levels = self.nav.levels();
        if levels.len() <= 1 {
            return x;
        }
        let titles: Vec<(usize, &str)> = levels
            .iter()
            .enumerate()
            .skip(1)
            .map(|(i, l)| (i, l.step.as_ref().map(|s| s.title.as_str()).unwrap_or("")))
            .collect();
        // Show at most the last two levels; earlier ones collapse into "…".
        let skip = titles.len().saturating_sub(2);
        let mut cx = x;
        let style = TextStyle::ui(CHIP_FONT).weight(500);
        let mut items: Vec<(Option<usize>, String)> = Vec::new();
        if skip > 0 {
            items.push((None, "…".into()));
        }
        for (i, title) in titles.into_iter().skip(skip) {
            items.push((Some(i), title.to_string()));
        }
        let n = items.len();
        for (k, (level, title)) in items.into_iter().enumerate() {
            let last = k + 1 == n;
            let tw = self.fx.measure(&title, style).min(CHIP_MAX_W);
            let w = tw + 16.0;
            if cx + w > x + max_w {
                break;
            }
            let r = Rect::new(cx, cy - 11.0, w, 22.0);
            let (bg, fg) = if last {
                (t.bg_select, t.accent)
            } else {
                (subtle(t, 0.06), t.text_dim)
            };
            p.fill_round(r, 5.0, bg);
            p.text(&title, r.pad(0.0, 8.0, 0.0, 8.0), style, fg, TextOpts::default());
            if let Some(l) = level {
                out.hits.push((r, Hit::Crumb(l)));
            }
            cx += w + 4.0;
        }
        cx + 4.0
    }

    fn paint_search(&self, p: &Painter, t: &Theme, r: Rect, out: &mut PaintOut) {
        let top = self.nav.top();
        let cy = r.cy();
        let icon_r = Rect::new(SEARCH_PAD_X, cy - SEARCH_ICON / 2.0, SEARCH_ICON, SEARCH_ICON);
        if self.is_loading() || self.busy_visible() {
            let a = self.anim_epoch.elapsed().as_secs_f32() * std::f32::consts::TAU / 0.8;
            p.arc_spinner(icon_r.cx(), icon_r.cy(), 5.5, a, t.text_dim, 1.6);
        } else {
            p.glyph(icons::SEARCH, icon_r, 14.0, t.text_dim);
        }
        let mut x = icon_r.right() + SEARCH_GAP;
        x = self.paint_chips(p, t, x, cy, WIDTH * 0.45, out);
        // Live preview on the right (input steps).
        let mut right = WIDTH - SEARCH_PAD_X;
        if let Some(StepKind::Input { preview: Some(f), .. }) = top.step.as_ref().map(|s| &s.kind) {
            if let Some(pv) = f(top.query.text()) {
                let max_w = WIDTH * 0.45;
                let lw = self.fx.measure(&pv.label, TextStyle::ui(15.0).weight(500)).min(max_w);
                let sw = pv
                    .sublabel
                    .as_ref()
                    .map(|s| self.fx.measure(s, TextStyle::ui(11.0)).min(max_w))
                    .unwrap_or(0.0);
                let bw = lw.max(sw) + 2.0;
                let bx = right - bw;
                if let Some(sub) = &pv.sublabel {
                    p.text(
                        &pv.label,
                        Rect::new(bx, r.y + 1.0, bw, 20.0),
                        TextStyle::ui(15.0).weight(500),
                        t.text,
                        TextOpts::default().align(Align::End),
                    );
                    p.text(
                        sub,
                        Rect::new(bx, r.y + 20.0, bw, 14.0),
                        TextStyle::ui(11.0),
                        t.text_dim,
                        TextOpts::default().align(Align::End),
                    );
                } else {
                    p.text(
                        &pv.label,
                        Rect::new(bx, r.y, bw, r.h),
                        TextStyle::ui(15.0).weight(500),
                        t.text,
                        TextOpts::default().align(Align::End),
                    );
                }
                right = bx - 12.0;
            }
        }
        let area = Rect::new(x, r.y + SEARCH_PAD_Y, (right - x).max(10.0), SEARCH_LINE);
        let placeholder = match &top.step {
            Some(s) if !s.placeholder.is_empty() => s.placeholder.clone(),
            Some(s) if matches!(s.kind, StepKind::Input { .. }) => "Enter value…".to_string(),
            Some(s) => format!("Search {}…", s.title),
            None => "Search commands…".to_string(),
        };
        out.hits.push((Rect::new(x, r.y, right - x, r.h), Hit::SearchText));
        self.paint_text_edit(
            p,
            t,
            area,
            &top.query,
            &placeholder,
            TextStyle::ui(SEARCH_FONT),
            false,
            true,
            Hit::SearchText,
            out,
        );
    }

    /// Single-line editable text with caret, selection and horizontal scroll
    /// (the caret is kept in view by scrolling just enough).
    #[allow(clippy::too_many_arguments)]
    fn paint_text_edit(
        &self,
        p: &Painter,
        t: &Theme,
        area: Rect,
        buf: &crate::textedit::TextBuf,
        placeholder: &str,
        style: TextStyle,
        password: bool,
        focused: bool,
        hit: Hit,
        out: &mut PaintOut,
    ) {
        let display: String = if password {
            "•".repeat(buf.char_count())
        } else {
            buf.text().to_string()
        };
        let opts = TextOpts {
            ellipsis: false,
            ..Default::default()
        };
        p.push_clip(area.inset(-1.0, -2.0));
        if display.is_empty() {
            p.text(placeholder, area, style, t.text_dim, TextOpts::default());
        }
        let Ok(l) = self.fx.layout(&display, style, 100_000.0, area.h, opts) else {
            p.pop_clip();
            return;
        };
        let to_disp = |byte: usize| -> u32 {
            if password {
                buf.char_index(byte) as u32
            } else {
                buf.utf16_index(byte)
            }
        };
        let (cx, _, _) = l.caret_pos(to_disp(buf.caret()));
        let scroll = (cx - (area.w - 2.0)).max(0.0);
        let ox = area.x - scroll;
        let (s, e) = buf.selection();
        if s != e && focused {
            let (a, b) = (to_disp(s), to_disp(e));
            for rr in l.range_rects(a, b - a) {
                p.fill(
                    Rect::new(ox + rr.x, area.y + rr.y, rr.w, rr.h),
                    t.accent.with_alpha(0.35),
                );
            }
        }
        if !display.is_empty() {
            p.draw_layout(&l, ox, area.y, t.text);
        }
        if focused && self.visible_caret() {
            let (_, cy, ch) = l.caret_pos(to_disp(buf.caret()));
            let h = if display.is_empty() { area.h * 0.8 } else { ch };
            let y = if display.is_empty() {
                area.y + area.h * 0.1
            } else {
                area.y + cy
            };
            p.fill(Rect::new((ox + cx).round() - 0.5, y, 1.5, h), t.accent);
        }
        if focused {
            out.caret = Some((ox + cx, area.y, area.h));
        }
        p.pop_clip();
        out_textbox(out, hit, (ox, area.y), display, style, None, password);
    }

    fn visible_caret(&self) -> bool {
        self.busy.is_none() && self.confirm.is_none() && caret_on(self)
    }

    pub fn busy_visible(&self) -> bool {
        self.busy.is_some() && self.busy_since.elapsed() >= BUSY_GRACE
    }

    fn paint_slider_bar(&self, p: &Painter, t: &Theme, r: Rect, out: &mut PaintOut) {
        let top = self.nav.top();
        let Some(step) = &top.step else { return };
        let StepKind::Slider { min, max, format, .. } = &step.kind else {
            return;
        };
        let Body::Slider { value, loaded, .. } = &top.body else {
            return;
        };
        let cy = r.cy();
        let icon_r = Rect::new(SEARCH_PAD_X, cy - SEARCH_ICON / 2.0, SEARCH_ICON, SEARCH_ICON);
        if !*loaded {
            let a = self.anim_epoch.elapsed().as_secs_f32() * std::f32::consts::TAU / 0.8;
            p.arc_spinner(icon_r.cx(), icon_r.cy(), 5.5, a, t.text_dim, 1.6);
        } else {
            let icon = if step.icon == Icon::None {
                Icon::named("eye")
            } else {
                step.icon.clone()
            };
            self.paint_icon(p, &icon, icon_r, 14.0, t.text_dim, out);
        }
        let mut x = icon_r.right() + SEARCH_GAP;
        x = self.paint_chips(p, t, x, cy, WIDTH * 0.4, out);
        let label = format(*value);
        let lw = self.fx.measure(&label, TextStyle::ui(14.0)).max(40.0);
        let right = WIDTH - SEARCH_PAD_X;
        p.text(
            &label,
            Rect::new(right - lw, r.y, lw, r.h),
            TextStyle::ui(14.0),
            t.text,
            TextOpts::default().align(Align::End),
        );
        let track = Rect::new(x + 4.0, cy - 2.0, (right - lw - 14.0 - x - 4.0).max(20.0), 4.0);
        let frac = if max > min {
            ((value - min) / (max - min)).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        p.fill_round(track, 2.0, t.border_strong);
        p.fill_round(Rect::new(track.x, track.y, track.w * frac, track.h), 2.0, t.accent);
        p.circle(track.x + track.w * frac, cy, 6.5, t.accent);
        p.circle(track.x + track.w * frac, cy, 3.0, WHITE.with_alpha(0.9));
        out.hits
            .push((Rect::new(track.x - 8.0, r.y, track.w + 16.0, r.h), Hit::SliderTrack));
    }

    fn paint_header_bar(&self, p: &Painter, t: &Theme, r: Rect) {
        let top = self.nav.top();
        let cy = r.cy();
        let icon_r = Rect::new(SEARCH_PAD_X, cy - SEARCH_ICON / 2.0, SEARCH_ICON, SEARCH_ICON);
        let mut dummy = PaintOut::default();
        let icon = match &top.body {
            Body::Hotkey { .. } => Icon::named("keyboard"),
            Body::SliderList { .. } => Icon::named("volume"),
            _ => top
                .step
                .as_ref()
                .map(|s| s.icon.clone())
                .filter(|i| *i != Icon::None)
                .unwrap_or(Icon::named("list")),
        };
        if self.busy_visible() || self.is_loading() {
            let a = self.anim_epoch.elapsed().as_secs_f32() * std::f32::consts::TAU / 0.8;
            p.arc_spinner(icon_r.cx(), icon_r.cy(), 5.5, a, t.text_dim, 1.6);
        } else {
            self.paint_icon(p, &icon, icon_r, 14.0, t.text_dim, &mut dummy);
        }
        let x = icon_r.right() + SEARCH_GAP;
        let x = self.paint_chips(p, t, x, cy, WIDTH * 0.5, &mut dummy);
        let (hint, pill) = match &top.body {
            Body::Form { .. } => ("Tab next field · Ctrl+Enter submit".to_string(), None),
            Body::Hotkey { .. } => ("Press the new shortcut".to_string(), None),
            Body::SliderList { rows, loading, .. } => (
                "↑↓ select · ←→ adjust · Shift 10% · Space mute".to_string(),
                Some(if *loading && rows.is_empty() {
                    "Loading…".to_string()
                } else {
                    format!("{} {}", rows.len(), if rows.len() == 1 { "item" } else { "items" })
                }),
            ),
            _ => (String::new(), None),
        };
        let mut right = WIDTH - SEARCH_PAD_X;
        if let Some(pill) = pill {
            let st = TextStyle::ui(10.0);
            let pw = self.fx.measure(&pill, st) + 14.0;
            let pr = Rect::new(right - pw, cy - 9.0, pw, 18.0);
            p.fill_round(pr, 9.0, t.bg_tab);
            p.stroke_round(pr, 9.0, t.border, 1.0);
            p.text(&pill, pr, st, t.text_dim, TextOpts::default().align(Align::Center));
            right = pr.x - 10.0;
        }
        if !hint.is_empty() && right > x {
            p.text(
                &hint,
                Rect::new(x, r.y, right - x, r.h),
                TextStyle::ui(11.0),
                t.text_dim,
                TextOpts::default().align(Align::End),
            );
        }
    }

    // ── State panel ────────────────────────────────────────────────────────

    fn paint_state(&self, p: &Painter, t: &Theme, r: Rect, kind: StateKind, title: &str, msg: &str) {
        let color = if kind == StateKind::Error { DANGER } else { t.text_dim };
        let title_style = TextStyle::ui(13.0).weight(600);
        let msg_style = TextStyle::ui(11.0);
        let max_text = WIDTH - 120.0;
        let tw = self.fx.measure(title, title_style).min(max_text);
        let mw = self.fx.measure(msg, msg_style).min(max_text);
        let block_w = 18.0 + 11.0 + tw.max(mw);
        let x0 = (WIDTH - block_w) / 2.0;
        let cy = r.cy();
        let icon_r = Rect::new(x0, cy - 9.0, 18.0, 18.0);
        match kind {
            StateKind::Loading => {
                let a = self.anim_epoch.elapsed().as_secs_f32() * std::f32::consts::TAU / 0.8;
                p.arc_spinner(icon_r.cx(), icon_r.cy(), 7.0, a, color, 1.8);
            }
            StateKind::Empty => p.glyph(icons::SEARCH, icon_r, 16.0, color),
            StateKind::Error => p.glyph(icons::glyph("x"), icon_r, 15.0, color),
        }
        let tx = icon_r.right() + 11.0;
        let tcol = if kind == StateKind::Error { DANGER } else { t.text };
        p.text(
            title,
            Rect::new(tx, cy - 17.0, max_text, 18.0),
            title_style,
            tcol,
            TextOpts::default(),
        );
        p.text(
            msg,
            Rect::new(tx, cy + 2.0, max_text, 16.0),
            msg_style,
            t.text_dim,
            TextOpts::default(),
        );
        p.hline(0.0, WIDTH, r.bottom(), t.border);
    }

    // ── List ───────────────────────────────────────────────────────────────

    fn paint_list(&self, p: &Painter, t: &Theme, r: Rect, detail: bool, content_h: f32, out: &mut PaintOut) {
        let top = self.nav.top();
        let list_w = if detail { WIDTH * (1.0 - DETAIL_FRACTION) } else { WIDTH };
        let view = Rect::new(r.x, r.y, list_w, r.h);
        p.push_clip(view);
        let first = ((top.scroll - LIST_PAD_Y) / ROW_H).floor().max(0.0) as usize;
        let count = (r.h / ROW_H).ceil() as usize + 2;
        let scrollbar = content_h > r.h + 0.5;
        let row_w = list_w - LIST_PAD_X * 2.0 - if scrollbar { 4.0 } else { 0.0 };
        for i in first..(first + count).min(self.rows.len()) {
            let y = r.y + LIST_PAD_Y + i as f32 * ROW_H - top.scroll;
            let rr = Rect::new(LIST_PAD_X, y, row_w, ROW_H);
            self.paint_row(p, t, rr, &self.rows[i], i == top.selected, out);
            let vis = Rect::new(
                rr.x,
                rr.y.max(r.y),
                rr.w,
                (rr.bottom().min(r.bottom()) - rr.y.max(r.y)).max(0.0),
            );
            if vis.h > 0.0 {
                out.hits.push((vis, Hit::Row(i)));
            }
        }
        p.pop_clip();
        if scrollbar {
            self.paint_scrollbar(p, t, view, content_h, top.scroll, out);
        }
        if detail {
            self.paint_detail(p, t, Rect::new(list_w, r.y, WIDTH - list_w, r.h), out);
        }
    }

    fn paint_scrollbar(&self, p: &Painter, t: &Theme, view: Rect, content_h: f32, scroll: f32, out: &mut PaintOut) {
        let (thumb, track) = scrollbar_geometry(view, content_h, scroll);
        out.hits.push((track, Hit::ScrollTrack));
        out.hits.push((thumb.inset(-3.0, 0.0), Hit::Scrollbar));
        let active = matches!(self.drag, Drag::Scrollbar { .. }) || self.hover == Some(Hit::Scrollbar);
        let c = if active { t.text_dim } else { t.border_strong };
        p.fill_round(thumb, 2.0, c);
    }

    fn paint_row(&self, p: &Painter, t: &Theme, r: Rect, row: &Row, selected: bool, out: &mut PaintOut) {
        let item = &*row.item;
        if selected {
            p.fill_round(r, ROW_RADIUS, t.accent);
        }
        let fg = if selected { WHITE } else { t.text };
        let sub_fg = if selected { SELECTED_SUB } else { t.text_dim };
        let mut x = r.x + ROW_PAD_X;
        let right_edge = r.right() - ROW_PAD_X;
        if item.icon != Icon::None {
            let ir = Rect::new(x, r.cy() - ICON / 2.0, ICON, ICON);
            let ic = if selected { WHITE } else { sub_fg };
            self.paint_icon(p, &item.icon, ir, ICON_GLYPH, ic, out);
            x += ICON + ROW_GAP;
        }
        // Right side: chevron, accessories.
        let mut right = right_edge;
        if item.is_folder {
            p.glyph(
                icons::CHEVRON_RIGHT,
                Rect::new(right - 10.0, r.y, 10.0, r.h),
                10.0,
                sub_fg,
            );
            right -= 10.0 + ROW_GAP;
        }
        for acc in item.accessories.iter().rev() {
            let w = self.paint_accessory(p, t, acc, right, r.cy(), selected, sub_fg, out);
            right -= w + 6.0;
        }
        // Sublabel (right-aligned in the label area, mono) then label.
        let sub = match &item.live {
            Some(live) => self.live_cache.get(&live.key).cloned().or_else(|| row.sub.clone()),
            None => row.sub.clone(),
        };
        let area_w = (right - x).max(0.0);
        let mut label_w = area_w;
        if let Some(sub) = sub.filter(|s| !s.is_empty()) {
            let st = TextStyle::mono(SUBLABEL_FONT);
            let sw = self.fx.measure(&sub, st).min(area_w * 0.55);
            p.text(
                &sub,
                Rect::new(right - sw, r.y, sw, r.h),
                st,
                sub_fg,
                TextOpts::default().align(Align::End),
            );
            label_w = (area_w - sw - 6.0).max(0.0);
        }
        let st = TextStyle::ui(LABEL_FONT);
        if let Ok(l) = self.fx.layout(&item.label, st, label_w, r.h, TextOpts::default()) {
            self.highlight_layout(p, t, &l, &item.label, &row.hl, selected);
            p.draw_layout(&l, x, r.y, fg);
        }
    }

    fn highlight_layout(&self, p: &Painter, t: &Theme, l: &TextLayout, label: &str, hl: &[usize], selected: bool) {
        if hl.is_empty() {
            return;
        }
        let color = if selected { WHITE } else { t.accent };
        let Some(brush) = p.new_brush(color) else { return };
        // Merge consecutive positions into ranges.
        let mut i = 0;
        while i < hl.len() {
            let start = hl[i];
            let mut end = start + 1;
            while i + 1 < hl.len() && hl[i + 1] == end {
                end += 1;
                i += 1;
            }
            let a = u16_of_char(label, start);
            let b = u16_of_char(label, end);
            l.highlight(a, b - a, &brush, Some(700));
            i += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_accessory(
        &self,
        p: &Painter,
        t: &Theme,
        acc: &commandeer_core::Accessory,
        right: f32,
        cy: f32,
        selected: bool,
        sub_fg: Color,
        out: &mut PaintOut,
    ) -> f32 {
        let st = TextStyle::mono(ACCESSORY_FONT);
        let color = if selected { WHITE } else { acc.color.unwrap_or(sub_fg) };
        let text = acc.text.clone().unwrap_or_default();
        let tw = if text.is_empty() {
            0.0
        } else {
            self.fx.measure(&text, st)
        };
        let has_icon = acc.icon.as_ref().is_some_and(|i| *i != Icon::None);
        let iw = if has_icon {
            10.0 + if tw > 0.0 { 4.0 } else { 0.0 }
        } else {
            0.0
        };
        let w = tw + iw + 10.0;
        let r = Rect::new(right - w, cy - 8.0, w, 16.0);
        p.fill_round(
            r,
            3.0,
            if selected {
                WHITE.with_alpha(0.16)
            } else {
                subtle(t, 0.06)
            },
        );
        let mut x = r.x + 5.0;
        if let Some(icon) = acc.icon.as_ref().filter(|_| has_icon) {
            self.paint_icon(p, icon, Rect::new(x, cy - 5.0, 10.0, 10.0), 9.0, color, out);
            x += iw;
        }
        if tw > 0.0 {
            p.text(&text, Rect::new(x, r.y, tw + 1.0, r.h), st, color, TextOpts::default());
        }
        w
    }

    // ── Grid ───────────────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    fn paint_grid(&self, p: &Painter, t: &Theme, r: Rect, cols: u32, detail: bool, content_h: f32, out: &mut PaintOut) {
        let top = self.nav.top();
        let list_w = if detail { WIDTH * (1.0 - DETAIL_FRACTION) } else { WIDTH };
        let view = Rect::new(r.x, r.y, list_w, r.h);
        let scrollbar = content_h > r.h + 0.5;
        let inner_w = list_w - GRID_PAD_X * 2.0 - if scrollbar { 4.0 } else { 0.0 };
        let cols_f = cols.max(1) as f32;
        let cell_w = (inner_w - GRID_GAP * (cols_f - 1.0)) / cols_f;
        p.push_clip(view);
        for (i, row) in self.rows.iter().enumerate() {
            let (gr, gc) = (i / cols as usize, i % cols as usize);
            let y = r.y + GRID_PAD_Y + gr as f32 * (GRID_CELL_H + GRID_GAP) - top.scroll;
            if y + GRID_CELL_H < r.y || y > r.bottom() {
                continue;
            }
            let cell = Rect::new(GRID_PAD_X + gc as f32 * (cell_w + GRID_GAP), y, cell_w, GRID_CELL_H);
            let selected = i == top.selected;
            if selected {
                p.fill_round(cell, GRID_RADIUS, t.accent);
            } else if self.hover == Some(Hit::Row(i)) {
                p.fill_round(cell, GRID_RADIUS, t.bg_hover);
            }
            let fg = if selected { WHITE } else { t.text };
            let item = &*row.item;
            let has_sub = row.sub.as_deref().is_some_and(|s| !s.is_empty());
            let block_h = GRID_ICON + 6.0 + 28.0 + if has_sub { 12.0 } else { 0.0 };
            let mut cy = cell.y + (cell.h - block_h) / 2.0;
            if item.icon != Icon::None {
                self.paint_icon(
                    p,
                    &item.icon,
                    Rect::new(cell.cx() - GRID_ICON / 2.0, cy, GRID_ICON, GRID_ICON),
                    20.0,
                    fg,
                    out,
                );
            }
            cy += GRID_ICON + 6.0;
            let st = TextStyle::ui(11.0);
            let opts = TextOpts {
                wrap: true,
                ellipsis: true,
                align: Align::Center,
                valign: Align::Start,
                line_height: 14.0 / 11.0,
            };
            if let Ok(l) = self.fx.layout(&item.label, st, cell.w - 8.0, 28.0, opts) {
                self.highlight_layout(p, t, &l, &item.label, &row.hl, selected);
                p.draw_layout(&l, cell.x + 4.0, cy, fg);
            }
            if let Some(sub) = row.sub.as_deref().filter(|s| !s.is_empty()) {
                let sc = if selected { SELECTED_SUB } else { t.text_dim };
                p.text(
                    sub,
                    Rect::new(cell.x + 4.0, cy + 28.0, cell.w - 8.0, 12.0),
                    TextStyle::mono(9.0),
                    sc,
                    TextOpts::default().align(Align::Center),
                );
            }
            out.hits.push((cell, Hit::Row(i)));
        }
        p.pop_clip();
        if scrollbar {
            self.paint_scrollbar(p, t, view, content_h, top.scroll, out);
        }
        if detail {
            self.paint_detail(p, t, Rect::new(list_w, r.y, WIDTH - list_w, r.h), out);
        }
    }

    // ── Detail pane ────────────────────────────────────────────────────────

    fn detail_height(&self, item: &Item, w: f32) -> f32 {
        let pieces = self.detail_pieces(item, w - DETAIL_PAD_X * 2.0);
        DETAIL_PAD_Y * 2.0 + pieces.iter().map(|p| p.h + p.gap_before).sum::<f32>()
    }

    /// Build the detail pane content as stacked laid-out pieces.
    fn detail_pieces(&self, item: &Item, w: f32) -> Vec<Piece> {
        let t = self.theme();
        let mut out = Vec::new();
        let mut push = |layout: Option<TextLayout>, kind: PieceKind, gap: f32, extra_h: f32| {
            let h = layout.as_ref().map(|l| l.height).unwrap_or(0.0) + extra_h;
            out.push(Piece {
                layout,
                kind,
                h,
                gap_before: gap,
            });
        };
        let title = self
            .fx
            .layout(
                &item.label,
                TextStyle::ui(13.0).weight(600),
                w,
                18.0,
                TextOpts::default(),
            )
            .ok();
        push(title, PieceKind::Text(t.text), 0.0, 0.0);
        for (k, v) in &item.metadata {
            let kl = self
                .fx
                .layout(&k.to_uppercase(), TextStyle::mono(10.0), w, 14.0, TextOpts::default())
                .ok();
            push(kl, PieceKind::Text(t.text_dim), 10.0, 0.0);
            let vl = self
                .fx
                .layout(v, TextStyle::mono(12.0), w, 1000.0, TextOpts::wrapped())
                .ok();
            push(vl, PieceKind::Text(t.text), 1.0, 0.0);
        }
        if let Some(md) = item.detail.as_deref().filter(|d| !d.trim().is_empty()) {
            let kl = self
                .fx
                .layout("DETAILS", TextStyle::mono(10.0), w, 14.0, TextOpts::default())
                .ok();
            push(kl, PieceKind::Text(t.text_dim), 12.0, 0.0);
            let mut first = true;
            for block in markdown::parse(md) {
                let gap = if first { 4.0 } else { 6.0 };
                first = false;
                match block {
                    Block::Heading(level, spans) => {
                        let size = match level {
                            1 => 16.0,
                            2 => 14.0,
                            _ => 12.0,
                        };
                        let l = self.spans_layout(&spans, TextStyle::ui(size).weight(600), w, 1.3);
                        push(l, PieceKind::Text(t.text), gap + 2.0, 0.0);
                    }
                    Block::Paragraph(spans) => {
                        let l = self.spans_layout(&spans, TextStyle::ui(12.0), w, 1.5);
                        push(l, PieceKind::Text(t.text), gap, 0.0);
                    }
                    Block::Bullet(n, spans) => {
                        let l = self.spans_layout(&spans, TextStyle::ui(12.0), w - 16.0, 1.5);
                        push(l, PieceKind::Bullet(n, t.text), gap - 3.0, 0.0);
                    }
                    Block::Quote(spans) => {
                        let l = self.spans_layout(&spans, TextStyle::ui(12.0), w - 13.0, 1.5);
                        push(l, PieceKind::Quote(t.text_dim), gap, 4.0);
                    }
                    Block::Code(code) => {
                        let l = self
                            .fx
                            .layout(&code, TextStyle::mono(11.0), w - 16.0, 10_000.0, TextOpts::wrapped())
                            .ok();
                        push(l, PieceKind::Code(t.text), gap, 16.0);
                    }
                    Block::Rule => push(None, PieceKind::Rule, gap, 1.0),
                }
            }
        }
        out
    }

    /// Lay out inline markdown spans with per-range styling.
    fn spans_layout(&self, spans: &[Span], style: TextStyle, w: f32, lh: f32) -> Option<TextLayout> {
        let text = markdown::plain(spans);
        let mut l = self
            .fx
            .layout(&text, style, w.max(10.0), 10_000.0, TextOpts::wrapped().line_height(lh))
            .ok()?;
        let mono = crate::gfx::family(&self.fx, Font::Mono);
        let mut pos = 0u32;
        for s in spans {
            let (txt, kind) = match s {
                Span::Text(t) => (t, 0),
                Span::Code(t) => (t, 1),
                Span::Bold(t) => (t, 2),
                Span::Italic(t) => (t, 3),
            };
            let len = txt.encode_utf16().count() as u32;
            match kind {
                1 => l.set_font(pos, len, &mono),
                2 => l.set_weight(pos, len, 600),
                3 => l.set_italic(pos, len),
                _ => {}
            }
            pos += len;
        }
        l.remeasure();
        Some(l)
    }

    fn paint_detail(&self, p: &Painter, t: &Theme, r: Rect, out: &mut PaintOut) {
        let Some(item) = self.selected_detail_item() else {
            return;
        };
        p.fill(Rect::new(r.x, r.y, 1.0, r.h), t.border);
        out.hits.push((r, Hit::Detail));
        let inner_w = r.w - DETAIL_PAD_X * 2.0;
        let pieces = self.detail_pieces(item, inner_w);
        let total: f32 = DETAIL_PAD_Y * 2.0 + pieces.iter().map(|p| p.h + p.gap_before).sum::<f32>();
        let scroll = self.detail_scroll.clamp(0.0, (total - r.h).max(0.0));
        p.push_clip(r);
        let x = r.x + DETAIL_PAD_X;
        let mut y = r.y + DETAIL_PAD_Y - scroll;
        for piece in &pieces {
            y += piece.gap_before;
            match piece.kind {
                PieceKind::Text(c) => {
                    if let Some(l) = &piece.layout {
                        p.draw_layout(l, x, y, c);
                    }
                }
                PieceKind::Bullet(n, c) => {
                    if let Some(l) = &piece.layout {
                        let marker = n.map(|n| format!("{n}.")).unwrap_or_else(|| "•".into());
                        p.text(
                            &marker,
                            Rect::new(x + 2.0, y, 14.0, 18.0),
                            TextStyle::ui(12.0),
                            t.text_dim,
                            TextOpts::default().valign(Align::Start),
                        );
                        p.draw_layout(l, x + 16.0, y, c);
                    }
                }
                PieceKind::Quote(c) => {
                    p.fill(Rect::new(x, y, 3.0, piece.h), t.border_strong);
                    if let Some(l) = &piece.layout {
                        p.draw_layout(l, x + 13.0, y + 2.0, c);
                    }
                }
                PieceKind::Code(c) => {
                    let br = Rect::new(x, y, inner_w, piece.h);
                    p.fill_round(br, 4.0, Color::rgba(0.5, 0.5, 0.5, 0.10));
                    p.stroke_round(br, 4.0, t.border, 1.0);
                    if let Some(l) = &piece.layout {
                        p.draw_layout(l, x + 8.0, y + 8.0, c);
                    }
                }
                PieceKind::Rule => p.fill(Rect::new(x, y, inner_w, 1.0), t.border),
            }
            y += piece.h;
        }
        p.pop_clip();
    }

    // ── Form ───────────────────────────────────────────────────────────────

    fn form_fields(&self) -> Option<(&[commandeer_core::FormField], &str)> {
        match self.nav.top().step.as_ref().map(|s| &s.kind) {
            Some(StepKind::Form {
                fields, submit_label, ..
            }) => Some((fields, submit_label)),
            _ => None,
        }
    }

    fn field_block_height(&self, f: &commandeer_core::FormField, error: bool) -> f32 {
        let control = match f.kind {
            FieldKind::TextArea => TEXTAREA_H,
            FieldKind::Checkbox => 24.0,
            _ => FIELD_H,
        };
        let desc = f
            .description
            .as_ref()
            .and_then(|d| {
                self.fx
                    .layout(
                        d,
                        TextStyle::mono(11.0),
                        WIDTH - FORM_PAD_X * 2.0,
                        1000.0,
                        TextOpts::wrapped().line_height(1.4),
                    )
                    .ok()
            })
            .map(|l| l.height + 4.0)
            .unwrap_or(0.0);
        15.0 + 4.0 + control + desc + if error { 16.0 } else { 0.0 }
    }

    /// Content-relative y of field `i`'s control.
    pub fn form_field_y(&self, i: usize) -> f32 {
        let Some((fields, _)) = self.form_fields() else {
            return 0.0;
        };
        let Body::Form { fields: st, .. } = &self.nav.top().body else {
            return 0.0;
        };
        let mut y = FORM_PAD_Y;
        for (k, f) in fields.iter().enumerate().take(i) {
            y += self.field_block_height(f, st[k].error.is_some()) + FORM_GAP;
        }
        y + 19.0
    }

    fn form_content_height(&self) -> f32 {
        let Some((fields, _)) = self.form_fields() else {
            return 0.0;
        };
        let Body::Form { fields: st, .. } = &self.nav.top().body else {
            return 0.0;
        };
        let mut y = FORM_PAD_Y;
        for (k, f) in fields.iter().enumerate() {
            y += self.field_block_height(f, st[k].error.is_some()) + FORM_GAP;
        }
        y + 4.0 + 33.0 + FORM_PAD_Y
    }

    fn paint_form(&self, p: &Painter, t: &Theme, r: Rect, content_h: f32, out: &mut PaintOut) {
        let Some((fields, submit)) = self.form_fields() else {
            return;
        };
        let Body::Form {
            fields: st,
            focus,
            scroll,
            ..
        } = &self.nav.top().body
        else {
            return;
        };
        p.push_clip(r);
        let x = FORM_PAD_X;
        let w = WIDTH - FORM_PAD_X * 2.0 - if content_h > r.h { 6.0 } else { 0.0 };
        let mut y = r.y + FORM_PAD_Y - scroll;
        let field_bg = t.bg_elevated;
        for (i, f) in fields.iter().enumerate() {
            let s = &st[i];
            let focused = *focus == i && self.confirm.is_none();
            p.text(
                &f.label,
                Rect::new(x, y, w, 15.0),
                TextStyle::mono(11.0).weight(500),
                t.text_dim,
                TextOpts::default(),
            );
            y += 19.0;
            let border = if s.error.is_some() {
                DANGER
            } else if focused {
                t.accent
            } else {
                t.border
            };
            match &f.kind {
                FieldKind::Text | FieldKind::Password => {
                    let fr = Rect::new(x, y, w, FIELD_H);
                    p.fill_round(fr, 6.0, field_bg);
                    p.stroke_round(fr, 6.0, border, 1.0);
                    let area = fr.pad(5.5, 10.0, 5.5, 10.0);
                    self.paint_text_edit(
                        p,
                        t,
                        area,
                        &s.text,
                        &f.placeholder,
                        TextStyle::ui(14.0),
                        f.kind == FieldKind::Password,
                        focused,
                        Hit::FieldText(i),
                        out,
                    );
                    out.hits.push((fr, Hit::FieldText(i)));
                    y += FIELD_H;
                }
                FieldKind::TextArea => {
                    let fr = Rect::new(x, y, w, TEXTAREA_H);
                    p.fill_round(fr, 6.0, field_bg);
                    p.stroke_round(fr, 6.0, border, 1.0);
                    self.paint_textarea(p, t, fr.pad(8.0, 10.0, 8.0, 10.0), s, &f.placeholder, focused, i, out);
                    out.hits.push((fr, Hit::FieldText(i)));
                    y += TEXTAREA_H;
                }
                FieldKind::Dropdown(opts) => {
                    let fr = Rect::new(x, y, w, FIELD_H);
                    p.fill_round(fr, 6.0, field_bg);
                    p.stroke_round(fr, 6.0, border, 1.0);
                    let label = opts.get(s.choice).map(|o| o.0.as_str()).unwrap_or("");
                    p.text(
                        label,
                        fr.pad(0.0, 30.0, 0.0, 10.0),
                        TextStyle::ui(14.0),
                        t.text,
                        TextOpts::default(),
                    );
                    p.glyph(
                        icons::CHEVRON_DOWN,
                        Rect::new(fr.right() - 26.0, fr.y, 16.0, fr.h),
                        10.0,
                        t.text_dim,
                    );
                    out.hits.push((fr, Hit::Dropdown(i)));
                    y += FIELD_H;
                }
                FieldKind::Checkbox => {
                    let br = Rect::new(x, y + 4.0, 16.0, 16.0);
                    if s.checked {
                        p.fill_round(br, 4.0, t.accent);
                        p.glyph(icons::CHECK, br, 10.0, WHITE);
                    } else {
                        p.stroke_round(br, 4.0, if focused { t.accent } else { t.border_strong }, 1.0);
                    }
                    if focused {
                        p.stroke_round(br.inset(-2.0, -2.0), 6.0, t.accent.with_alpha(0.45), 1.0);
                    }
                    let text = if f.placeholder.is_empty() {
                        "Enable"
                    } else {
                        f.placeholder.as_str()
                    };
                    p.text(
                        text,
                        Rect::new(x + 24.0, y, w - 24.0, 24.0),
                        TextStyle::ui(13.0),
                        t.text,
                        TextOpts::default(),
                    );
                    out.hits.push((Rect::new(x, y, w, 24.0), Hit::Checkbox(i)));
                    y += 24.0;
                }
            }
            if let Some(d) = &f.description {
                y += 4.0;
                if let Ok(l) = self.fx.layout(
                    d,
                    TextStyle::mono(11.0),
                    WIDTH - FORM_PAD_X * 2.0,
                    1000.0,
                    TextOpts::wrapped().line_height(1.4),
                ) {
                    p.draw_layout(&l, x, y, t.text_dim);
                    y += l.height;
                }
            }
            if let Some(e) = &s.error {
                p.text(
                    e,
                    Rect::new(x, y + 2.0, w, 14.0),
                    TextStyle::ui(11.0),
                    DANGER,
                    TextOpts::default(),
                );
                y += 16.0;
            }
            y += FORM_GAP;
        }
        y += 4.0;
        let br = Rect::new(x, y, w, 33.0);
        let focused = *focus == fields.len();
        let hover = self.hover == Some(Hit::Submit);
        let (bg, fg) = if focused {
            (t.accent, WHITE)
        } else if hover {
            (t.bg_select, t.text)
        } else {
            (field_bg, t.text)
        };
        p.fill_round(br, 6.0, bg);
        p.stroke_round(br, 6.0, if focused { t.accent } else { t.border }, 1.0);
        let label = if self.busy_visible() { "Working…" } else { submit };
        let label = if label.is_empty() { "Submit" } else { label };
        p.text(
            label,
            br,
            TextStyle::mono(13.0).weight(500),
            fg,
            TextOpts::default().align(Align::Center),
        );
        out.hits.push((br, Hit::Submit));
        p.pop_clip();
        if content_h > r.h + 0.5 {
            let (thumb, _) = scrollbar_geometry(r, content_h, *scroll);
            p.fill_round(thumb, 2.0, t.border_strong);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_textarea(
        &self,
        p: &Painter,
        t: &Theme,
        area: Rect,
        s: &crate::app::FieldState,
        placeholder: &str,
        focused: bool,
        i: usize,
        out: &mut PaintOut,
    ) {
        let style = TextStyle::ui(13.0);
        p.push_clip(area.inset(-2.0, -2.0));
        if s.text.is_empty() {
            p.text(
                placeholder,
                Rect::new(area.x, area.y, area.w, 19.0),
                style,
                t.text_dim,
                TextOpts::default(),
            );
        }
        let opts = TextOpts::wrapped().line_height(1.45);
        if let Ok(l) = self.fx.layout(s.text.text(), style, area.w, 100_000.0, opts) {
            let (_, cy, ch) = l.caret_pos(s.text.utf16_index(s.text.caret()));
            // Keep the caret line in view.
            let scroll = (cy + ch - area.h).max(0.0).max(0.0);
            let oy = area.y - scroll;
            let (a, b) = s.text.selection();
            if a != b && focused {
                let (ua, ub) = (s.text.utf16_index(a), s.text.utf16_index(b));
                for rr in l.range_rects(ua, ub - ua) {
                    p.fill(
                        Rect::new(area.x + rr.x, oy + rr.y, rr.w.max(3.0), rr.h),
                        t.accent.with_alpha(0.35),
                    );
                }
            }
            p.draw_layout(&l, area.x, oy, t.text);
            if focused && self.visible_caret() {
                let (cx, cy, ch) = l.caret_pos(s.text.utf16_index(s.text.caret()));
                let h = if s.text.is_empty() { 17.0 } else { ch };
                p.fill(Rect::new((area.x + cx).round() - 0.5, oy + cy, 1.5, h), t.accent);
            }
            if focused {
                let (cx, cy, ch) = l.caret_pos(s.text.utf16_index(s.text.caret()));
                out.caret = Some((area.x + cx, oy + cy, ch));
            }
            out_textbox(
                out,
                Hit::FieldText(i),
                (area.x, oy),
                s.text.text().to_string(),
                style,
                Some(area.w),
                false,
            );
        }
        p.pop_clip();
    }

    fn paint_dropdown(&self, p: &Painter, t: &Theme, out: &mut PaintOut) {
        let Body::Form {
            dropdown: Some((fi, hi)),
            scroll,
            ..
        } = &self.nav.top().body
        else {
            return;
        };
        let Some((fields, _)) = self.form_fields() else { return };
        let Some(FieldKind::Dropdown(opts)) = fields.get(*fi).map(|f| &f.kind) else {
            return;
        };
        let Some((body, _)) = self.layout().body else { return };
        let y = body.y + self.form_field_y(*fi) - scroll + FIELD_H + 4.0;
        let x = FORM_PAD_X;
        let w = WIDTH - FORM_PAD_X * 2.0;
        let n = opts.len().min(8);
        let r = Rect::new(x, y, w, n as f32 * 26.0 + 8.0);
        p.fill_round(
            r.inset(-1.0, -1.0).pad(2.0, 0.0, -4.0, 0.0),
            8.0,
            Color::rgba(0.0, 0.0, 0.0, 0.18),
        );
        p.fill_round(r, 7.0, over(t.bg_elevated, over(t.bg, Color::rgba(0.0, 0.0, 0.0, 1.0))));
        p.stroke_round(r, 7.0, t.border_strong, 1.0);
        let first = hi.saturating_sub(n - 1).min(opts.len().saturating_sub(n));
        for (k, (label, _)) in opts.iter().enumerate().skip(first).take(n) {
            let rr = Rect::new(x + 4.0, y + 4.0 + (k - first) as f32 * 26.0, w - 8.0, 26.0);
            let sel = k == *hi;
            if sel {
                p.fill_round(rr, 5.0, t.accent);
            }
            p.text(
                label,
                rr.pad(0.0, 10.0, 0.0, 10.0),
                TextStyle::ui(13.0),
                if sel { WHITE } else { t.text },
                TextOpts::default(),
            );
            out.hits.push((rr, Hit::DropdownOption(*fi, k)));
        }
    }

    // ── Hotkey capture ─────────────────────────────────────────────────────

    fn paint_hotkey(&self, p: &Painter, t: &Theme, r: Rect) {
        let top = self.nav.top();
        let Some(StepKind::HotkeyCapture { current, .. }) = top.step.as_ref().map(|s| &s.kind) else {
            return;
        };
        let Body::Hotkey { held, pressed } = &top.body else {
            return;
        };
        let (combo, live) = if let Some(pr) = pressed {
            (pr.clone(), true)
        } else if !held.is_empty() {
            (format!("{held}…"), true)
        } else if current.is_empty() {
            ("None".to_string(), false)
        } else {
            (current.clone(), false)
        };
        let title = if live { "New shortcut" } else { "Current shortcut" };
        p.text(
            title,
            Rect::new(0.0, r.y + 12.0, WIDTH, 16.0),
            TextStyle::ui(11.0),
            t.text_dim,
            TextOpts::default().align(Align::Center),
        );
        // Keycaps.
        let parts: Vec<&str> = combo.split('+').filter(|s| !s.is_empty()).collect();
        let st = TextStyle::mono(14.0).weight(500);
        let widths: Vec<f32> = parts.iter().map(|s| self.fx.measure(s, st).max(14.0) + 22.0).collect();
        let plus_w = 18.0;
        let total: f32 = widths.iter().sum::<f32>() + plus_w * (parts.len().saturating_sub(1)) as f32;
        let mut x = (WIDTH - total) / 2.0;
        let y = r.y + 36.0;
        for (k, part) in parts.iter().enumerate() {
            let kr = Rect::new(x, y, widths[k], 34.0);
            p.fill_round(kr.pad(2.0, 0.0, -2.0, 0.0), 6.0, t.border_strong);
            p.fill_round(
                kr,
                6.0,
                over(subtle(t, 0.08), over(t.bg, Color::rgba(0.0, 0.0, 0.0, 1.0))),
            );
            p.stroke_round(kr, 6.0, if live { t.accent } else { t.border_strong }, 1.0);
            p.text(
                part,
                kr,
                st,
                if live { t.accent } else { t.text },
                TextOpts::default().align(Align::Center),
            );
            x += widths[k];
            if k + 1 < parts.len() {
                p.text(
                    "+",
                    Rect::new(x, y, plus_w, 34.0),
                    TextStyle::ui(13.0),
                    t.text_dim,
                    TextOpts::default().align(Align::Center),
                );
                x += plus_w;
            }
        }
        let hint = if live && !current.is_empty() {
            format!("Current: {current}   ·   Backspace clears · Esc cancels")
        } else {
            "Hold modifiers, then press a key · Backspace clears · Esc cancels".to_string()
        };
        p.text(
            &hint,
            Rect::new(0.0, r.y + 82.0, WIDTH, 16.0),
            TextStyle::ui(11.0),
            t.text_dim,
            TextOpts::default().align(Align::Center),
        );
    }

    // ── Slider list (mixer) ────────────────────────────────────────────────

    fn paint_mixer(&self, p: &Painter, t: &Theme, r: Rect, content_h: f32, out: &mut PaintOut) {
        let top = self.nav.top();
        let Body::SliderList { rows, .. } = &top.body else {
            return;
        };
        p.push_clip(r);
        let scrollbar = content_h > r.h + 0.5;
        let w = WIDTH - 16.0 - if scrollbar { 4.0 } else { 0.0 };
        for (i, row) in rows.iter().enumerate() {
            let y = r.y + 7.0 + i as f32 * (MIXER_ROW_H + 2.0) - top.scroll;
            if y + MIXER_ROW_H < r.y || y > r.bottom() {
                continue;
            }
            let rr = Rect::new(8.0, y, w, MIXER_ROW_H);
            let sel = i == top.selected;
            if sel {
                p.fill_round(rr, ROW_RADIUS, t.accent);
            }
            out.hits.push((rr, Hit::MixerRow(i)));
            let fg = if sel { WHITE } else { t.text };
            let sub_fg = if sel { SELECTED_SUB } else { t.text_dim };
            // Icon well.
            let ir = Rect::new(rr.x + 9.0, rr.cy() - 15.0, 30.0, 30.0);
            if !sel {
                p.fill_round(ir, 7.0, t.bg_tab);
            }
            let opacity_col = if row.muted {
                sub_fg.with_alpha(sub_fg.a * 0.6)
            } else {
                sub_fg
            };
            match &row.icon {
                Icon::None => p.glyph(
                    if row.muted { icons::MUTE } else { icons::VOLUME },
                    ir,
                    15.0,
                    opacity_col,
                ),
                icon => self.paint_icon(p, icon, ir.inset(3.0, 3.0), 15.0, opacity_col, out),
            }
            // Name + state.
            let name_x = ir.right() + 10.0;
            let name_w = 150.0;
            p.text(
                &row.label,
                Rect::new(name_x, rr.y + 9.0, name_w, 17.0),
                TextStyle::ui(12.0),
                fg,
                TextOpts::default(),
            );
            let state = row
                .sublabel
                .clone()
                .unwrap_or_else(|| if row.muted { "Muted".into() } else { String::new() });
            if !state.is_empty() {
                p.text(
                    &state,
                    Rect::new(name_x, rr.y + 27.0, name_w, 13.0),
                    TextStyle::ui(9.5),
                    sub_fg,
                    TextOpts::default(),
                );
            }
            // Mute button + value on the right, slider in between.
            let mute_r = Rect::new(rr.right() - 9.0 - 28.0, rr.cy() - 14.0, 28.0, 28.0);
            if self.hover == Some(Hit::MixerMute(i)) {
                p.fill_round(mute_r, 6.0, if sel { WHITE.with_alpha(0.18) } else { t.bg_hover });
            }
            let mute_col = if row.muted && !sel { DANGER } else { fg };
            p.glyph(
                if row.muted { icons::MUTE } else { icons::VOLUME },
                mute_r,
                14.0,
                mute_col,
            );
            out.hits.push((mute_r, Hit::MixerMute(i)));
            let val_r = Rect::new(mute_r.x - 10.0 - 42.0, rr.y, 42.0, rr.h);
            let pct = format!("{}%", (row.value * 100.0).round() as i32);
            p.text(
                &pct,
                val_r,
                TextStyle::mono(11.0),
                if row.muted { sub_fg } else { fg },
                TextOpts::default().align(Align::End),
            );
            let tx = name_x + name_w + 10.0;
            let track = Rect::new(tx, rr.cy() - 2.0, (val_r.x - 12.0 - tx).max(40.0), 4.0);
            let frac = row.value.clamp(0.0, 1.0) as f32;
            let base = if sel {
                SELECTED_SUB.with_alpha(0.45)
            } else {
                t.border_strong
            };
            p.fill_round(track, 2.0, base);
            let fill = if row.muted {
                if sel {
                    SELECTED_SUB
                } else {
                    t.text_dim
                }
            } else if sel {
                WHITE
            } else {
                t.accent
            };
            p.fill_round(Rect::new(track.x, track.y, track.w * frac, track.h), 2.0, fill);
            p.circle(track.x + track.w * frac, track.cy(), 5.0, fill);
            out.hits
                .push((Rect::new(track.x - 6.0, rr.y, track.w + 12.0, rr.h), Hit::MixerTrack(i)));
        }
        p.pop_clip();
        if scrollbar {
            self.paint_scrollbar(p, t, r, content_h, top.scroll, out);
        }
    }

    // ── Panels ─────────────────────────────────────────────────────────────

    fn paint_panel(&self, p: &Painter, t: &Theme, index: usize, r: Rect) {
        let st = &self.panel_states[index];
        let x = PANEL_PAD_X;
        let w = WIDTH - PANEL_PAD_X * 2.0;
        let Some(data) = &st.data else {
            let title = self.panels[index].id().to_string();
            p.text(
                &title,
                Rect::new(x, r.y + 8.0, w, 16.0),
                TextStyle::mono(11.0).weight(600),
                t.text,
                TextOpts::default(),
            );
            let a = self.anim_epoch.elapsed().as_secs_f32() * std::f32::consts::TAU / 1.0;
            p.arc_spinner(WIDTH - PANEL_PAD_X - 6.0, r.y + 16.0, 4.5, a, t.text_dim, 1.4);
            p.text(
                "Loading…",
                Rect::new(x, r.y + 32.0, w, 15.0),
                TextStyle::mono(10.0),
                t.text_dim,
                TextOpts::default(),
            );
            return;
        };
        if is_compact(data) {
            // Horizontal cells, like v1's System Stats.
            let n = data.rows.len() as f32;
            let gap = 16.0;
            let cw = (w - gap * (n - 1.0)) / n;
            for (k, row) in data.rows.iter().enumerate() {
                let cx = x + k as f32 * (cw + gap);
                self.paint_bar_row(p, t, row, Rect::new(cx, r.y + 8.0, cw, 23.0));
            }
            return;
        }
        let mut y = r.y + 8.0;
        let title_w = self.fx.measure(&data.title, TextStyle::mono(11.0).weight(600));
        let mut tx = x;
        if data.icon != Icon::None {
            let mut dummy = PaintOut::default();
            self.paint_icon(
                p,
                &data.icon,
                Rect::new(x, y + 1.0, 14.0, 14.0),
                12.0,
                t.text_dim,
                &mut dummy,
            );
            tx += 20.0;
        }
        p.text(
            &data.title,
            Rect::new(tx, y, title_w + 2.0, 16.0),
            TextStyle::mono(11.0).weight(600),
            t.text,
            TextOpts::default(),
        );
        if st.in_flight {
            let a = self.anim_epoch.elapsed().as_secs_f32() * std::f32::consts::TAU / 1.0;
            p.arc_spinner(WIDTH - PANEL_PAD_X - 6.0, y + 8.0, 4.5, a, t.text_dim, 1.4);
        }
        y += 16.0 + 8.0;
        for row in &data.rows {
            let h = if row.fraction.is_some() { 23.0 } else { 15.0 };
            self.paint_bar_row(p, t, row, Rect::new(x, y, w, h));
            y += h + 10.0;
        }
        if let Some(e) = &data.error {
            if let Ok(l) = self.fx.layout(
                e,
                TextStyle::mono(11.0),
                w,
                1000.0,
                TextOpts::wrapped().line_height(1.4),
            ) {
                p.draw_layout(&l, x, y, DANGER);
            }
        }
    }

    /// Label left, value (+ hint) right, optional bar below.
    fn paint_bar_row(&self, p: &Painter, t: &Theme, row: &commandeer_core::PanelRow, r: Rect) {
        let label_st = TextStyle::mono(11.0);
        let val_st = TextStyle::mono(10.0);
        let frac = row.fraction.map(|f| f.clamp(0.0, 1.0));
        let (val_color, bar_color) = match row.tone {
            Tone::Normal => (t.text, t.accent),
            tone => (tone_color(tone), tone_color(tone)),
        };
        // Right side: "hint · value".
        let vw = self.fx.measure(&row.value, val_st);
        let mut right = r.right();
        p.text(
            &row.value,
            Rect::new(right - vw - 1.0, r.y, vw + 1.0, 15.0),
            val_st,
            val_color,
            TextOpts::default(),
        );
        right -= vw + 1.0;
        if let Some(h) = row.hint.as_ref().filter(|h| !h.is_empty()) {
            let dot = " · ";
            let dw = self.fx.measure(dot, val_st);
            p.text(
                dot,
                Rect::new(right - dw, r.y, dw, 15.0),
                val_st,
                t.text_dim.with_alpha(0.6),
                TextOpts::default(),
            );
            right -= dw;
            let hw = self.fx.measure(h, val_st).min(r.w * 0.5);
            p.text(
                h,
                Rect::new(right - hw, r.y, hw, 15.0),
                val_st,
                t.text_dim,
                TextOpts::default().align(Align::End),
            );
            right -= hw;
        }
        p.text(
            &row.label,
            Rect::new(r.x, r.y, (right - r.x - 8.0).max(0.0), 15.0),
            label_st,
            t.text,
            TextOpts::default(),
        );
        if let Some(f) = frac {
            let track = Rect::new(r.x, r.y + 19.0, r.w, 4.0);
            p.fill_round(track, 2.0, subtle(t, 0.08));
            p.fill_round(Rect::new(track.x, track.y, track.w * f, 4.0), 2.0, bar_color);
        }
    }

    // ── Footer ─────────────────────────────────────────────────────────────

    fn paint_footer(&self, p: &Painter, t: &Theme, r: Rect, out: &mut PaintOut) {
        let top = self.nav.top();
        let cy = r.cy();
        let st = TextStyle::mono(FOOTER_FONT);
        let mut x = 10.0;
        // Left: selected item icon + primary action.
        let (icon, label) = if self.busy_visible() {
            (Icon::None, Some("Running…".to_string()))
        } else {
            match &top.body {
                Body::Root | Body::List { .. } => match self.selected_row() {
                    Some(row) => (row.item.icon.clone(), action_label(&row.item)),
                    None => (Icon::None, None),
                },
                Body::Input => (Icon::None, Some("Submit".into())),
                Body::Slider { .. } => (Icon::None, Some("Done".into())),
                Body::Form { .. } => (Icon::None, Some("Submit".into())),
                Body::Hotkey { .. } => (Icon::None, None),
                Body::SliderList { .. } => (Icon::None, Some("Toggle Mute".into())),
            }
        };
        if icon != Icon::None {
            self.paint_icon(p, &icon, Rect::new(x, cy - 7.0, 14.0, 14.0), 11.0, t.text_dim, out);
            x += 14.0 + 6.0;
        }
        if let Some(label) = label {
            let lw = self.fx.measure(&label, st).min(260.0);
            let hover = self.hover == Some(Hit::FooterAction);
            let kw = self.kbd_width("↵");
            let ar = Rect::new(x - 4.0, cy - 10.0, lw + kw + 14.0, 20.0);
            if hover {
                p.fill_round(ar, 4.0, subtle(t, 0.06));
            }
            p.text(
                &label,
                Rect::new(x, r.y, lw + 1.0, r.h),
                st,
                if hover { t.text } else { t.text_dim },
                TextOpts::default(),
            );
            self.paint_kbd(p, t, "↵", x + lw + 6.0, cy);
            out.hits.push((ar, Hit::FooterAction));
        }
        // Right: key hints.
        let hints: Vec<(&str, &str)> = match &top.body {
            Body::Root if top.query.is_empty() => vec![("↑↓", "Navigate"), ("Esc", "Close")],
            Body::Root => vec![("↑↓", "Navigate"), ("Esc", "Clear")],
            Body::List { grid: Some(_), .. } => vec![("←→↑↓", "Navigate"), ("Esc", "Back")],
            Body::List { .. } => vec![("↑↓", "Navigate"), ("Esc", "Back")],
            Body::Input => vec![("Esc", "Back")],
            Body::Slider { .. } => vec![("←→", "Adjust"), ("Shift", "×10"), ("Esc", "Back")],
            Body::Form { .. } => vec![("Tab", "Next"), ("Ctrl+↵", "Submit"), ("Esc", "Back")],
            Body::Hotkey { .. } => vec![("⌫", "Clear"), ("Esc", "Cancel")],
            Body::SliderList { .. } => vec![("Space", "Mute"), ("Esc", "Back")],
        };
        let mut rx = WIDTH - 10.0;
        for (key, label) in hints.iter().rev() {
            let lw = self.fx.measure(label, st);
            p.text(
                label,
                Rect::new(rx - lw - 1.0, r.y, lw + 1.0, r.h),
                st,
                t.text_dim,
                TextOpts::default(),
            );
            rx -= lw + 5.0;
            let kw = self.kbd_width(key);
            self.paint_kbd(p, t, key, rx - kw, cy);
            rx -= kw + 12.0;
        }
    }

    fn kbd_width(&self, key: &str) -> f32 {
        self.fx.measure(key, TextStyle::mono(KBD_FONT)) + 10.0
    }

    fn paint_kbd(&self, p: &Painter, t: &Theme, key: &str, x: f32, cy: f32) {
        let w = self.kbd_width(key);
        let r = Rect::new(x, cy - 8.0, w, 16.0);
        p.fill_round(r, 3.0, subtle(t, 0.06));
        p.stroke_round(r, 3.0, t.border, 1.0);
        p.text(
            key,
            r,
            TextStyle::mono(KBD_FONT),
            t.text_dim,
            TextOpts::default().align(Align::Center),
        );
    }

    // ── Overlays ───────────────────────────────────────────────────────────

    fn paint_confirm(&self, p: &Painter, t: &Theme, full: Rect, out: &mut PaintOut) {
        let Some(c) = &self.confirm else { return };
        let Some(conf) = &c.item.confirm else { return };
        p.fill(
            full,
            over(t.bg.with_alpha(0.94), Color::rgba(0.0, 0.0, 0.0, 0.0)).with_alpha(0.94),
        );
        out.hits.push((full, Hit::ConfirmBackdrop));
        let cw = 360.0f32.min(WIDTH - 40.0);
        let inner = cw - 36.0;
        let title = self
            .fx
            .layout(
                &conf.title,
                TextStyle::ui(15.0).weight(600),
                inner,
                1000.0,
                TextOpts::wrapped(),
            )
            .ok();
        let msg = (!conf.message.is_empty())
            .then(|| {
                self.fx
                    .layout(
                        &conf.message,
                        TextStyle::ui(12.0),
                        inner,
                        1000.0,
                        TextOpts::wrapped().line_height(1.4),
                    )
                    .ok()
            })
            .flatten();
        let th = title.as_ref().map(|l| l.height).unwrap_or(0.0);
        let mh = msg.as_ref().map(|l| l.height + 4.0).unwrap_or(0.0);
        let ch = 18.0 + th + mh + 14.0 + 30.0 + 18.0;
        let card = Rect::new((WIDTH - cw) / 2.0, (full.h - ch) / 2.0, cw, ch);
        p.fill_round(card.pad(4.0, -2.0, -10.0, -2.0), 14.0, Color::rgba(0.0, 0.0, 0.0, 0.16));
        p.fill_round(
            card,
            12.0,
            over(t.bg_elevated, over(t.bg, Color::rgba(0.0, 0.0, 0.0, 1.0))),
        );
        p.stroke_round(card, 12.0, t.border, 1.0);
        let mut y = card.y + 18.0;
        if let Some(l) = &title {
            p.draw_layout(l, card.x + 18.0, y, t.text);
            y += th;
        }
        if let Some(l) = &msg {
            p.draw_layout(l, card.x + 18.0, y + 4.0, t.text_dim);
        }
        let by = card.bottom() - 18.0 - 30.0;
        let bst = TextStyle::ui(13.0);
        let confirm_label = if conf.confirm_label.is_empty() {
            "Confirm"
        } else {
            conf.confirm_label.as_str()
        };
        let ow = self.fx.measure(confirm_label, bst.weight(600)) + 28.0;
        let cw2 = self.fx.measure("Cancel", bst) + 28.0;
        let ok = Rect::new(card.right() - 18.0 - ow, by, ow, 30.0);
        let cancel = Rect::new(ok.x - 8.0 - cw2, by, cw2, 30.0);
        let danger = conf.destructive;
        let tint = if danger { DANGER } else { t.accent };
        // Cancel.
        let cancel_focus = !c.focus_confirm;
        p.fill_round(
            cancel,
            6.0,
            if cancel_focus {
                t.bg_select
            } else {
                Color::rgba(0.0, 0.0, 0.0, 0.0)
            },
        );
        p.stroke_round(cancel, 6.0, t.border, 1.0);
        p.text("Cancel", cancel, bst, t.text, TextOpts::default().align(Align::Center));
        // Confirm.
        if c.focus_confirm {
            p.fill_round(ok, 6.0, tint);
        }
        p.stroke_round(ok, 6.0, tint, 1.0);
        p.text(
            confirm_label,
            ok,
            bst.weight(600),
            if c.focus_confirm { WHITE } else { tint },
            TextOpts::default().align(Align::Center),
        );
        out.hits.push((ok, Hit::ConfirmOk));
        out.hits.push((cancel, Hit::ConfirmCancel));
    }

    /// Toasts stack upwards from just above the footer (newest at the bottom).
    fn paint_toasts(&self, p: &Painter, t: &Theme, bottom: f32) {
        let now = Instant::now();
        let mut y = bottom - 8.0 - 30.0;
        for toast in self.toasts.iter().rev() {
            let age = now.duration_since(toast.born).as_secs_f32();
            let ttl = toast.ttl.as_secs_f32();
            let a = (age / 0.18).min(1.0).min(((ttl + 0.2 - age) / 0.2).clamp(0.0, 1.0));
            if a <= 0.0 {
                continue;
            }
            let st = TextStyle::ui(13.0);
            let tw = self.fx.measure(&toast.message, st).min(WIDTH * 0.8);
            let (glyph, color) = toast_style(toast.kind, t);
            let w = tw + 24.0 + 20.0;
            let r = Rect::new((WIDTH - w) / 2.0, y + (1.0 - a) * 8.0, w, 30.0);
            let bg = over(t.bg_elevated, over(t.bg, Color::rgba(0.0, 0.0, 0.0, 1.0)));
            p.fill_round(r.pad(3.0, -1.0, -5.0, -1.0), 8.0, Color::rgba(0.0, 0.0, 0.0, 0.18 * a));
            p.fill_round(r, 6.0, bg.with_alpha(a));
            p.stroke_round(r, 6.0, t.border.with_alpha(t.border.a * a), 1.0);
            p.glyph(glyph, Rect::new(r.x + 10.0, r.y, 14.0, r.h), 12.0, color.with_alpha(a));
            let text_color = if toast.kind == ToastKind::Info { t.text } else { color };
            p.text(
                &toast.message,
                Rect::new(r.x + 30.0, r.y, tw + 2.0, r.h),
                st,
                text_color.with_alpha(a),
                TextOpts::default(),
            );
            y -= 36.0;
        }
    }
}

pub fn toast_style(kind: ToastKind, t: &Theme) -> (char, Color) {
    match kind {
        ToastKind::Info => (icons::INFO, t.accent),
        ToastKind::Success => (icons::SUCCESS, SUCCESS),
        ToastKind::Error => (icons::ERROR, DANGER),
    }
}

/// Thumb and track rects for a vertical scrollbar along `view`'s right edge.
pub fn scrollbar_geometry(view: Rect, content_h: f32, scroll: f32) -> (Rect, Rect) {
    let track = Rect::new(view.right() - 7.0, view.y + 3.0, 4.0, view.h - 6.0);
    let thumb_h = (track.h * view.h / content_h).max(24.0).min(track.h);
    let max_scroll = (content_h - view.h).max(1.0);
    let ty = track.y + (scroll / max_scroll).clamp(0.0, 1.0) * (track.h - thumb_h);
    (Rect::new(track.x, ty, 4.0, thumb_h), track)
}

/// Panels whose rows are all short bars render as one horizontal strip.
fn is_compact(d: &PanelData) -> bool {
    !d.rows.is_empty()
        && d.rows.len() <= 4
        && d.error.is_none()
        && d.rows
            .iter()
            .all(|r| r.fraction.is_some() && r.hint.as_deref().is_none_or(str::is_empty))
}

pub fn panel_height(d: Option<&PanelData>) -> f32 {
    let Some(d) = d else {
        return 8.0 + 16.0 + 8.0 + 15.0 + 10.0;
    };
    if is_compact(d) {
        return 8.0 + 23.0 + 10.0;
    }
    let mut h = 8.0 + 16.0 + 8.0;
    for r in &d.rows {
        h += if r.fraction.is_some() { 23.0 } else { 15.0 } + 10.0;
    }
    if let Some(e) = &d.error {
        let lines = (e.chars().count() as f32 / 90.0).ceil().max(1.0);
        h += lines * 15.4 + 10.0;
    }
    h
}

fn out_textbox(
    out: &mut PaintOut,
    hit: Hit,
    origin: (f32, f32),
    text: String,
    style: TextStyle,
    wrap: Option<f32>,
    password: bool,
) {
    out.text_boxes.push(TextBox {
        hit,
        origin,
        text,
        style,
        wrap,
        password,
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StateKind {
    Loading,
    Empty,
    Error,
}

enum PieceKind {
    Text(Color),
    Bullet(Option<u32>, Color),
    Quote(Color),
    Code(Color),
    Rule,
}

struct Piece {
    layout: Option<TextLayout>,
    kind: PieceKind,
    h: f32,
    gap_before: f32,
}
