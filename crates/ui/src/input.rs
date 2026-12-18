//! Keyboard and mouse handling for the palette window.

use std::time::{Duration, Instant};

use commandeer_core::{FieldKind, StepKind};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Input::Ime::{
    ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow, CFS_POINT, COMPOSITIONFORM,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{App, Body, Drag, Hit};
use crate::gfx::{Rect, TextOpts};
use crate::handle::WM_APP_WAKE;
use crate::hotkey::{self, Mods};
use crate::nav::{self, Dir};
use crate::paint::{scrollbar_geometry, BodyView};
use crate::style;
use crate::textedit::TextBuf;
use crate::window::{self, Effect, SHOWING};

const WM_MOUSELEAVE: u32 = 0x02A3;
const WHEEL_STEP: f32 = style::ROW_H * 3.0;

fn key_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(vk.0 as i32) < 0 }
}

pub fn mods() -> Mods {
    Mods {
        ctrl: key_down(VK_CONTROL),
        alt: key_down(VK_MENU),
        shift: key_down(VK_SHIFT),
        win: key_down(VK_LWIN) || key_down(VK_RWIN),
    }
}

fn loword(v: usize) -> u16 {
    (v & 0xFFFF) as u16
}

fn point_from_lparam(lp: LPARAM) -> (i32, i32) {
    let x = (lp.0 & 0xFFFF) as u16 as i16 as i32;
    let y = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

/// Result of a text-editing key.
#[derive(Default)]
struct Edit {
    handled: bool,
    changed: bool,
}

impl App {
    /// Window procedure body. `None` = fall through to `DefWindowProc`.
    pub fn on_message(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_APP_WAKE => {
                self.drain();
                Some(LRESULT(0))
            }
            WM_TIMER => {
                self.on_timer(wp.0);
                Some(LRESULT(0))
            }
            WM_ACTIVATE => {
                let inactive = loword(wp.0) as u32 == WA_INACTIVE;
                if inactive && self.visible && self.auto_hide && !SHOWING.with(|s| s.get()) {
                    self.hide();
                }
                None
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = VIRTUAL_KEY(wp.0 as u16);
                if msg == WM_SYSKEYDOWN && vk == VK_F4 {
                    self.hide();
                    return Some(LRESULT(0));
                }
                let handled = self.on_key(vk);
                self.caret_epoch = Instant::now();
                self.invalidate();
                if handled || msg == WM_SYSKEYDOWN {
                    Some(LRESULT(0))
                } else {
                    None
                }
            }
            WM_KEYUP | WM_SYSKEYUP => {
                if let Body::Hotkey { held, pressed } = &mut self.nav.top_mut().body {
                    if pressed.is_none() {
                        *held = mods().prefix();
                        self.invalidate();
                    }
                }
                if msg == WM_SYSKEYUP {
                    Some(LRESULT(0))
                } else {
                    None
                }
            }
            WM_CHAR => {
                if let Some(c) = self.utf16.push(wp.0 as u16) {
                    self.on_char(c);
                }
                Some(LRESULT(0))
            }
            WM_SYSCHAR => Some(LRESULT(0)),
            WM_MOUSEMOVE => {
                let (x, y) = point_from_lparam(lp);
                self.on_mouse_move(hwnd, x, y);
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.hover = None;
                self.last_mouse = None;
                self.invalidate();
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                let (x, y) = point_from_lparam(lp);
                self.on_mouse_down(x, y);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let (x, y) = point_from_lparam(lp);
                self.on_mouse_up(x, y);
                Some(LRESULT(0))
            }
            WM_CAPTURECHANGED => {
                self.drag = Drag::None;
                None
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
                let (sx, sy) = point_from_lparam(lp);
                let mut pt = POINT { x: sx, y: sy };
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
                }
                self.on_wheel(pt.x, pt.y, delta);
                Some(LRESULT(0))
            }
            WM_SETCURSOR => {
                if loword(lp.0 as usize) as u32 == HTCLIENT {
                    let text = matches!(self.hover, Some(Hit::SearchText) | Some(Hit::FieldText(_)));
                    unsafe {
                        if let Ok(c) = LoadCursorW(None, if text { IDC_IBEAM } else { IDC_ARROW }) {
                            SetCursor(c);
                        }
                    }
                    return Some(LRESULT(1));
                }
                None
            }
            WM_DPICHANGED => {
                self.dpi = (loword(wp.0) as u32).max(48);
                self.bitmaps.clear();
                self.invalidate();
                Some(LRESULT(0))
            }
            WM_IME_STARTCOMPOSITION => {
                self.position_ime(hwnd);
                None
            }
            WM_MOUSEACTIVATE => Some(LRESULT(MA_ACTIVATE as isize)),
            _ => None,
        }
    }

    fn position_ime(&self, hwnd: HWND) {
        let Some((x, y, _)) = self.caret_rect else { return };
        let s = self.scale();
        unsafe {
            let himc = ImmGetContext(hwnd);
            if himc.0.is_null() {
                return;
            }
            let form = COMPOSITIONFORM {
                dwStyle: CFS_POINT,
                ptCurrentPos: POINT {
                    x: (x * s) as i32,
                    y: (y * s) as i32,
                },
                ..Default::default()
            };
            let _ = ImmSetCompositionWindow(himc, &form);
            let _ = ImmReleaseContext(hwnd, himc);
        }
    }

    // ── Keyboard ───────────────────────────────────────────────────────────

    /// Returns true if the key was consumed.
    fn on_key(&mut self, vk: VIRTUAL_KEY) -> bool {
        let m = mods();
        // Confirmation owns the keyboard.
        if let Some(c) = &mut self.confirm {
            match vk {
                VK_ESCAPE => self.resolve_confirm(false),
                VK_RETURN => {
                    let ok = c.focus_confirm;
                    self.resolve_confirm(ok);
                }
                VK_LEFT | VK_RIGHT | VK_TAB => {
                    c.focus_confirm = !c.focus_confirm;
                    self.invalidate();
                }
                _ => {}
            }
            return true;
        }
        if matches!(self.nav.top().body, Body::Hotkey { .. }) {
            return self.hotkey_key(vk, m);
        }
        if vk == VK_ESCAPE {
            self.escape();
            return true;
        }
        // Ctrl+, opens Settings from anywhere in the palette.
        if vk == VK_OEM_COMMA && m.ctrl && !m.alt && !m.shift && !m.win {
            self.navigate_to(commandeer_core::SETTINGS_COMMAND_ID.to_string());
            return true;
        }
        // v1's palette shortcut: Ctrl+G toggles Game Mode (not in text forms).
        if vk.0 == u16::from(b'G')
            && m.ctrl
            && !m.alt
            && !m.shift
            && !m.win
            && !matches!(self.nav.top().body, Body::Form { .. })
        {
            self.toggle_game_mode();
            return true;
        }
        match &self.nav.top().body {
            Body::Root | Body::List { .. } => self.list_key(vk, m),
            Body::Input => self.input_key(vk, m),
            Body::Slider { .. } => self.slider_key(vk, m),
            Body::Form { .. } => self.form_key(vk, m),
            Body::SliderList { .. } => self.mixer_key(vk, m),
            Body::Hotkey { .. } => false,
        }
    }

    fn escape(&mut self) {
        if let Body::Form { dropdown, .. } = &mut self.nav.top_mut().body {
            if dropdown.is_some() {
                *dropdown = None;
                self.invalidate();
                return;
            }
        }
        if self.nav.depth() > 0 {
            self.pop();
        } else if !self.nav.root().query.is_empty() {
            self.nav.root_mut().query.clear();
            self.query_changed();
        } else {
            self.hide();
        }
    }

    fn hotkey_key(&mut self, vk: VIRTUAL_KEY, m: Mods) -> bool {
        if self.busy.is_some() {
            return true;
        }
        if vk == VK_ESCAPE && !m.any() {
            self.pop();
            return true;
        }
        if vk == VK_BACK && !m.any() {
            self.commit_hotkey(String::new());
            return true;
        }
        if hotkey::is_modifier(vk.0) {
            if let Body::Hotkey { held, .. } = &mut self.nav.top_mut().body {
                *held = m.prefix();
            }
            return true;
        }
        if let Some(combo) = hotkey::format_hotkey(vk.0, m) {
            self.commit_hotkey(combo);
        }
        true
    }

    fn move_selection(&mut self, to: usize) {
        let top = self.nav.top_mut();
        if top.selected != to {
            top.selected = to;
            self.reveal_selection();
            self.selection_changed();
        } else {
            self.reveal_selection();
        }
    }

    fn page_rows(&self) -> isize {
        let vh = self.list_viewport();
        match self.nav.top().grid() {
            Some(cols) => ((vh / (style::GRID_CELL_H + style::GRID_GAP)).floor().max(1.0) as isize) * cols as isize,
            None => (vh / style::ROW_H).floor().max(1.0) as isize - 1,
        }
    }

    fn list_key(&mut self, vk: VIRTUAL_KEY, m: Mods) -> bool {
        let n = self.rows.len();
        let sel = self.nav.top().selected;
        let grid = self.nav.top().grid();
        let query_empty = self.nav.top().query.is_empty();
        match vk {
            VK_UP | VK_DOWN => {
                let to = match grid {
                    Some(cols) => nav::grid_move(sel, if vk == VK_UP { Dir::Up } else { Dir::Down }, cols as usize, n),
                    None => nav::wrap_move(sel, if vk == VK_UP { -1 } else { 1 }, n),
                };
                self.move_selection(to);
                true
            }
            VK_LEFT | VK_RIGHT if grid.is_some() && !m.shift && !m.ctrl => {
                let dir = if vk == VK_LEFT { Dir::Left } else { Dir::Right };
                let to = nav::grid_move(sel, dir, grid.unwrap() as usize, n);
                self.move_selection(to);
                true
            }
            VK_LEFT if query_empty && self.nav.depth() > 0 && !m.shift => {
                self.pop();
                true
            }
            VK_RIGHT if query_empty && !m.shift => {
                if let Some(row) = self.rows.get(sel) {
                    if row.item.is_folder {
                        self.activate_row(sel);
                    }
                }
                true
            }
            VK_PRIOR | VK_NEXT => {
                let page = self.page_rows();
                let to = nav::clamp_move(sel, if vk == VK_PRIOR { -page } else { page }, n);
                self.move_selection(to);
                true
            }
            VK_HOME | VK_END if query_empty => {
                let to = if vk == VK_HOME { 0 } else { n.saturating_sub(1) };
                self.move_selection(to);
                true
            }
            VK_RETURN => {
                if !m.alt {
                    self.activate_row(sel);
                }
                true
            }
            VK_BACK if query_empty => {
                if self.nav.depth() > 0 {
                    self.pop();
                }
                true
            }
            VK_TAB => true,
            _ => self.edit_query(vk, m),
        }
    }

    fn edit_query(&mut self, vk: VIRTUAL_KEY, m: Mods) -> bool {
        let hwnd = self.hwnd;
        let e = edit_text(&mut self.nav.top_mut().query, vk, m, false, false, hwnd);
        if e.changed {
            self.query_changed();
        }
        e.handled
    }

    fn input_key(&mut self, vk: VIRTUAL_KEY, m: Mods) -> bool {
        match vk {
            VK_RETURN => {
                self.commit_input();
                true
            }
            VK_BACK if self.nav.top().query.is_empty() => {
                self.pop();
                true
            }
            _ => self.edit_query(vk, m),
        }
    }

    fn slider_key(&mut self, vk: VIRTUAL_KEY, m: Mods) -> bool {
        let top = self.nav.top();
        let Some(StepKind::Slider { min, max, step, .. }) = top.step.as_ref().map(|s| &s.kind) else {
            return false;
        };
        let (min, max, step) = (*min, *max, if *step > 0.0 { *step } else { 1.0 });
        let Body::Slider { value, .. } = &top.body else {
            return false;
        };
        let v = *value;
        let mult = if m.shift { 10.0 } else { 1.0 };
        match vk {
            VK_LEFT | VK_DOWN => self.slider_set(v - step * mult),
            VK_RIGHT | VK_UP => self.slider_set(v + step * mult),
            VK_PRIOR => self.slider_set(v + step * 10.0),
            VK_NEXT => self.slider_set(v - step * 10.0),
            VK_HOME => self.slider_set(min),
            VK_END => self.slider_set(max),
            VK_RETURN | VK_BACK => self.pop(),
            _ => return false,
        }
        true
    }

    fn mixer_key(&mut self, vk: VIRTUAL_KEY, m: Mods) -> bool {
        let top = self.nav.top();
        let Body::SliderList { rows, .. } = &top.body else {
            return false;
        };
        let n = rows.len();
        let sel = top.selected.min(n.saturating_sub(1));
        let value = rows.get(sel).map(|r| r.value);
        match vk {
            VK_UP | VK_DOWN => {
                let to = nav::clamp_move(sel, if vk == VK_UP { -1 } else { 1 }, n);
                self.nav.top_mut().selected = to;
                self.reveal_selection();
            }
            VK_LEFT | VK_RIGHT => {
                if let Some(v) = value {
                    let d = if m.shift { 0.10 } else { 0.01 } * if vk == VK_LEFT { -1.0 } else { 1.0 };
                    // Snap to whole percents so repeated steps stay tidy.
                    let nv = ((v + d) * 100.0).round() / 100.0;
                    self.mixer_set(sel, nv);
                }
            }
            VK_SPACE | VK_RETURN => {
                if n > 0 {
                    self.mixer_toggle_mute(sel);
                }
            }
            VK_HOME => {
                self.nav.top_mut().selected = 0;
                self.reveal_selection();
            }
            VK_END => {
                self.nav.top_mut().selected = n.saturating_sub(1);
                self.reveal_selection();
            }
            VK_BACK => self.pop(),
            _ => return false,
        }
        self.invalidate();
        true
    }

    // ── Form ───────────────────────────────────────────────────────────────

    fn form_kinds(&self) -> Vec<FieldKind> {
        match self.nav.top().step.as_ref().map(|s| &s.kind) {
            Some(StepKind::Form { fields, .. }) => fields.iter().map(|f| f.kind.clone()).collect(),
            _ => Vec::new(),
        }
    }

    fn form_focus(&mut self, to: usize) {
        if let Body::Form { focus, dropdown, .. } = &mut self.nav.top_mut().body {
            *focus = to;
            *dropdown = None;
        }
        self.reveal_form_focus();
        self.caret_epoch = Instant::now();
        self.invalidate();
    }

    fn reveal_form_focus(&mut self) {
        let Body::Form { focus, .. } = &self.nav.top().body else {
            return;
        };
        let focus = *focus;
        let kinds = self.form_kinds();
        let (y, h) = if focus >= kinds.len() {
            let total = self.form_content_height_pub();
            (total - style::FORM_PAD_Y - 33.0, 33.0)
        } else {
            let h = if kinds[focus] == FieldKind::TextArea {
                style::TEXTAREA_H
            } else {
                style::FIELD_H
            };
            (self.form_field_y(focus) - 19.0, h + 19.0)
        };
        let view = self.list_viewport();
        if let Body::Form { scroll, .. } = &mut self.nav.top_mut().body {
            if y < *scroll {
                *scroll = (y - 4.0).max(0.0);
            } else if y + h > *scroll + view {
                *scroll = y + h - view + 8.0;
            }
        }
        self.clamp_scroll();
    }

    fn form_key(&mut self, vk: VIRTUAL_KEY, m: Mods) -> bool {
        let kinds = self.form_kinds();
        let n = kinds.len();
        let Body::Form { focus, dropdown, .. } = &self.nav.top().body else {
            return false;
        };
        let (focus, dropdown) = (*focus, *dropdown);
        let kind = kinds.get(focus).cloned();
        // Open dropdown list owns navigation keys.
        if let Some((fi, hi)) = dropdown {
            let count = match &kinds[fi] {
                FieldKind::Dropdown(o) => o.len(),
                _ => 0,
            };
            match vk {
                VK_UP | VK_DOWN => {
                    let to = nav::clamp_move(hi, if vk == VK_UP { -1 } else { 1 }, count);
                    if let Body::Form { dropdown, .. } = &mut self.nav.top_mut().body {
                        *dropdown = Some((fi, to));
                    }
                }
                VK_RETURN | VK_SPACE => self.pick_dropdown(fi, hi),
                VK_TAB => self.pick_dropdown(fi, hi),
                _ => {}
            }
            self.invalidate();
            return true;
        }
        if vk == VK_RETURN && m.ctrl {
            self.submit_form();
            return true;
        }
        match vk {
            VK_TAB => {
                let to = if m.shift {
                    nav::wrap_move(focus, -1, n + 1)
                } else {
                    nav::wrap_move(focus, 1, n + 1)
                };
                self.form_focus(to);
                return true;
            }
            VK_RETURN => {
                match kind {
                    None => self.submit_form(),
                    Some(FieldKind::TextArea) => {
                        self.with_field_text(focus, |t| t.insert("\n"));
                    }
                    Some(FieldKind::Dropdown(_)) => self.form_focus((focus + 1).min(n)),
                    _ => self.form_focus((focus + 1).min(n)),
                }
                return true;
            }
            VK_UP | VK_DOWN if kind != Some(FieldKind::TextArea) => {
                let to = nav::clamp_move(focus, if vk == VK_UP { -1 } else { 1 }, n + 1);
                self.form_focus(to);
                return true;
            }
            _ => {}
        }
        match kind {
            None => {
                if vk == VK_SPACE {
                    self.submit_form();
                    return true;
                }
                false
            }
            Some(FieldKind::Checkbox) => {
                if vk == VK_SPACE {
                    self.toggle_checkbox(focus);
                    return true;
                }
                vk == VK_LEFT || vk == VK_RIGHT
            }
            Some(FieldKind::Dropdown(opts)) => {
                match vk {
                    VK_SPACE => self.open_dropdown(focus),
                    VK_LEFT | VK_RIGHT => {
                        let d = if vk == VK_LEFT { -1 } else { 1 };
                        if let Body::Form { fields, .. } = &mut self.nav.top_mut().body {
                            let c = &mut fields[focus].choice;
                            *c = nav::wrap_move(*c, d, opts.len());
                        }
                        self.invalidate();
                    }
                    _ => return false,
                }
                true
            }
            Some(FieldKind::TextArea) if vk == VK_UP || vk == VK_DOWN => {
                self.textarea_vertical(focus, vk == VK_UP, m.shift);
                true
            }
            Some(k) => {
                let hwnd = self.hwnd;
                let multiline = k == FieldKind::TextArea;
                let password = k == FieldKind::Password;
                let mut e = Edit::default();
                if let Body::Form { fields, .. } = &mut self.nav.top_mut().body {
                    e = edit_text(&mut fields[focus].text, vk, m, multiline, password, hwnd);
                    if e.changed {
                        fields[focus].error = None;
                    }
                }
                if e.changed {
                    self.invalidate();
                }
                e.handled
            }
        }
    }

    fn form_content_height_pub(&self) -> f32 {
        match self.layout().body {
            Some((_, BodyView::Form { content_h })) => content_h,
            _ => 0.0,
        }
    }

    fn with_field_text(&mut self, i: usize, f: impl FnOnce(&mut TextBuf)) {
        if let Body::Form { fields, .. } = &mut self.nav.top_mut().body {
            if let Some(st) = fields.get_mut(i) {
                f(&mut st.text);
                st.error = None;
            }
        }
        self.invalidate();
    }

    fn toggle_checkbox(&mut self, i: usize) {
        if let Body::Form { fields, .. } = &mut self.nav.top_mut().body {
            if let Some(st) = fields.get_mut(i) {
                st.checked = !st.checked;
                st.error = None;
            }
        }
        self.invalidate();
    }

    fn open_dropdown(&mut self, i: usize) {
        if let Body::Form { fields, dropdown, .. } = &mut self.nav.top_mut().body {
            *dropdown = Some((i, fields[i].choice));
        }
        self.invalidate();
    }

    fn pick_dropdown(&mut self, i: usize, k: usize) {
        if let Body::Form { fields, dropdown, .. } = &mut self.nav.top_mut().body {
            fields[i].choice = k;
            fields[i].error = None;
            *dropdown = None;
        }
        self.invalidate();
    }

    /// Up/Down inside a textarea: move the caret one visual line.
    fn textarea_vertical(&mut self, i: usize, up: bool, extend: bool) {
        let Some(tb) = self.text_boxes.iter().find(|b| b.hit == Hit::FieldText(i)).cloned() else {
            return;
        };
        let Body::Form { fields, .. } = &self.nav.top().body else {
            return;
        };
        let buf = &fields[i].text;
        let Ok(l) = self.fx.layout(
            buf.text(),
            tb.style,
            tb.wrap.unwrap_or(400.0),
            100_000.0,
            TextOpts::wrapped().line_height(1.45),
        ) else {
            return;
        };
        let (x, y, h) = l.caret_pos(buf.utf16_index(buf.caret()));
        let ny = if up { y - h * 0.5 } else { y + h * 1.5 };
        let pos = if ny < 0.0 {
            0
        } else {
            let u = l.hit(x, ny);
            buf.byte_from_utf16(u)
        };
        let pos = if !up && ny > l.height { buf.text().len() } else { pos };
        self.with_field_text(i, |t| t.set_caret(pos, extend));
    }

    // ── Characters ─────────────────────────────────────────────────────────

    fn on_char(&mut self, c: char) {
        if (c as u32) < 0x20 || c == '\u{7f}' || self.confirm.is_some() {
            return;
        }
        let mut s = [0u8; 4];
        let s = c.encode_utf8(&mut s);
        match &self.nav.top().body {
            Body::Root | Body::List { .. } | Body::Input => {
                self.nav.top_mut().query.insert(s);
                self.query_changed();
            }
            Body::Form { focus, dropdown, .. } => {
                if dropdown.is_some() {
                    return;
                }
                let focus = *focus;
                let kinds = self.form_kinds();
                if matches!(
                    kinds.get(focus),
                    Some(FieldKind::Text | FieldKind::Password | FieldKind::TextArea)
                ) {
                    self.with_field_text(focus, |t| t.insert(s));
                }
            }
            _ => {}
        }
        self.caret_epoch = Instant::now();
        self.invalidate();
    }

    // ── Mouse ──────────────────────────────────────────────────────────────

    fn to_dip(&self, x: i32, y: i32) -> (f32, f32) {
        let s = self.scale();
        (x as f32 / s, y as f32 / s)
    }

    pub fn hit_at(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits
            .iter()
            .rev()
            .find(|(r, _)| r.contains(x, y))
            .map(|(_, h)| h.clone())
    }

    fn on_mouse_move(&mut self, hwnd: HWND, px: i32, py: i32) {
        let moved = self.last_mouse != Some((px, py));
        if self.last_mouse.is_none() {
            unsafe {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
            }
        }
        // The very first move after showing only records the position: rows
        // re-rendering under a stationary cursor must not steal the selection.
        let first = self.last_mouse.is_none();
        self.last_mouse = Some((px, py));
        let (x, y) = self.to_dip(px, py);
        if self.drag != Drag::None {
            self.drag_to(x, y);
            return;
        }
        let hit = self.hit_at(x, y);
        if hit != self.hover {
            self.hover = hit.clone();
            self.invalidate();
        }
        if !moved || first || self.confirm.is_some() {
            return;
        }
        if let Some(Hit::Row(i)) = hit {
            if self.nav.top().selected != i {
                self.nav.top_mut().selected = i;
                self.selection_changed();
            }
        }
        if let Some(Hit::DropdownOption(fi, k)) = hit {
            if let Body::Form { dropdown, .. } = &mut self.nav.top_mut().body {
                *dropdown = Some((fi, k));
                self.invalidate();
            }
        }
    }

    fn on_mouse_down(&mut self, px: i32, py: i32) {
        let (x, y) = self.to_dip(px, py);
        let hit = self.hit_at(x, y);
        let now = Instant::now();
        let double = matches!(&self.last_click, Some((t, h)) if Some(h) == hit.as_ref() && now.duration_since(*t) < Duration::from_millis(unsafe { GetDoubleClickTime() } as u64));
        self.last_click = hit.clone().map(|h| (now, h));
        // Clicking anywhere but the open dropdown closes it.
        if let Body::Form { dropdown, .. } = &mut self.nav.top_mut().body {
            if dropdown.is_some() && !matches!(hit, Some(Hit::DropdownOption(..))) {
                *dropdown = None;
                self.invalidate();
                if matches!(hit, Some(Hit::Dropdown(_))) {
                    return;
                }
            }
        }
        let Some(hit) = hit else { return };
        let shift = mods().shift;
        match hit {
            Hit::ConfirmOk => self.resolve_confirm(true),
            Hit::ConfirmCancel => self.resolve_confirm(false),
            Hit::ConfirmBackdrop => {}
            Hit::Row(i) => {
                if self.nav.top().selected != i {
                    self.nav.top_mut().selected = i;
                    self.selection_changed();
                }
            }
            Hit::Scrollbar => {
                if let Some((view, content_h, scroll)) = self.scroll_view() {
                    let (thumb, _) = scrollbar_geometry(view, content_h, scroll);
                    self.start_drag(Drag::Scrollbar { grab: y - thumb.y });
                }
            }
            Hit::ScrollTrack => {
                if let Some((view, content_h, scroll)) = self.scroll_view() {
                    let (thumb, _) = scrollbar_geometry(view, content_h, scroll);
                    self.start_drag(Drag::Scrollbar { grab: thumb.h / 2.0 });
                    self.drag_to(x, y);
                }
            }
            Hit::SearchText => {
                if let Some(pos) = self.caret_from_point(&Hit::SearchText, x, y) {
                    let q = &mut self.nav.top_mut().query;
                    if double {
                        q.select_word_at(pos);
                    } else {
                        q.set_caret(pos, shift);
                        self.start_drag(Drag::SearchText);
                    }
                }
            }
            Hit::FieldText(i) => {
                self.form_focus(i);
                if let Some(pos) = self.caret_from_point(&Hit::FieldText(i), x, y) {
                    self.with_field_text(i, |t| {
                        if double {
                            t.select_word_at(pos)
                        } else {
                            t.set_caret(pos, shift)
                        }
                    });
                    if !double {
                        self.start_drag(Drag::FieldText(i));
                    }
                }
            }
            Hit::Checkbox(i) => {
                self.form_focus(i);
                self.toggle_checkbox(i);
            }
            Hit::Dropdown(i) => {
                self.form_focus(i);
                self.open_dropdown(i);
            }
            Hit::DropdownOption(i, k) => self.pick_dropdown(i, k),
            Hit::Submit => {
                let n = self.form_kinds().len();
                self.form_focus(n);
                self.submit_form();
            }
            Hit::SliderTrack => {
                self.start_drag(Drag::Slider);
                self.drag_to(x, y);
            }
            Hit::MixerRow(i) => {
                self.nav.top_mut().selected = i;
            }
            Hit::MixerTrack(i) => {
                self.nav.top_mut().selected = i;
                self.start_drag(Drag::MixerSlider(i));
                self.drag_to(x, y);
            }
            Hit::MixerMute(i) => {
                self.nav.top_mut().selected = i;
                self.mixer_toggle_mute(i);
            }
            Hit::FooterAction => self.footer_action(),
            Hit::Crumb(level) => {
                while self.nav.depth() > level {
                    self.pop();
                }
            }
            Hit::Detail => {}
        }
        self.caret_epoch = Instant::now();
        self.invalidate();
    }

    fn on_mouse_up(&mut self, px: i32, py: i32) {
        let (x, y) = self.to_dip(px, py);
        if self.drag != Drag::None {
            self.drag = Drag::None;
            window::queue(Effect::ReleaseCapture);
            self.invalidate();
            return;
        }
        // Rows activate on a full click (down + up on the same row).
        if let (Some(Hit::Row(i)), Some((_, Hit::Row(j)))) = (self.hit_at(x, y), &self.last_click) {
            if i == *j && self.confirm.is_none() {
                self.activate_row(i);
            }
        }
    }

    fn footer_action(&mut self) {
        match &self.nav.top().body {
            Body::Root | Body::List { .. } => {
                let sel = self.nav.top().selected;
                self.activate_row(sel);
            }
            Body::Input => self.commit_input(),
            Body::Slider { .. } => self.pop(),
            Body::Form { .. } => self.submit_form(),
            Body::SliderList { .. } => {
                let sel = self.nav.top().selected;
                self.mixer_toggle_mute(sel);
            }
            Body::Hotkey { .. } => {}
        }
    }

    fn start_drag(&mut self, d: Drag) {
        self.drag = d;
        window::queue(Effect::Capture(self.hwnd));
    }

    /// The scrollable viewport of the body: (view rect, content height, scroll).
    fn scroll_view(&self) -> Option<(Rect, f32, f32)> {
        let lay = self.layout();
        let top = self.nav.top();
        match lay.body? {
            (r, BodyView::List { detail, content_h }) | (r, BodyView::Grid { detail, content_h, .. }) => {
                let w = if detail {
                    style::WIDTH * (1.0 - style::DETAIL_FRACTION)
                } else {
                    style::WIDTH
                };
                Some((Rect::new(r.x, r.y, w, r.h), content_h, top.scroll))
            }
            (r, BodyView::Mixer { content_h }) => Some((r, content_h, top.scroll)),
            (r, BodyView::Form { content_h }) => match &top.body {
                Body::Form { scroll, .. } => Some((r, content_h, *scroll)),
                _ => None,
            },
            _ => None,
        }
    }

    fn drag_to(&mut self, x: f32, y: f32) {
        match self.drag.clone() {
            Drag::None => {}
            Drag::Scrollbar { grab } => {
                if let Some((view, content_h, scroll)) = self.scroll_view() {
                    let (thumb, track) = scrollbar_geometry(view, content_h, scroll);
                    let range = (track.h - thumb.h).max(1.0);
                    let frac = ((y - grab - track.y) / range).clamp(0.0, 1.0);
                    let s = frac * (content_h - view.h).max(0.0);
                    let top = self.nav.top_mut();
                    if let Body::Form { scroll, .. } = &mut top.body {
                        *scroll = s;
                    } else {
                        top.scroll = s;
                    }
                    self.invalidate();
                }
            }
            Drag::Slider => {
                if let Some((r, _)) = self.hits.iter().find(|(_, h)| *h == Hit::SliderTrack) {
                    let track = r.inset(8.0, 0.0);
                    let frac = ((x - track.x) / track.w.max(1.0)).clamp(0.0, 1.0) as f64;
                    if let Some(StepKind::Slider { min, max, .. }) = self.nav.top().step.as_ref().map(|s| &s.kind) {
                        let v = min + (max - min) * frac;
                        self.slider_set(v);
                    }
                }
            }
            Drag::MixerSlider(i) => {
                if let Some((r, _)) = self.hits.iter().find(|(_, h)| *h == Hit::MixerTrack(i)) {
                    let track = r.inset(6.0, 0.0);
                    let frac = ((x - track.x) / track.w.max(1.0)).clamp(0.0, 1.0) as f64;
                    self.mixer_set(i, (frac * 100.0).round() / 100.0);
                }
            }
            Drag::SearchText => {
                if let Some(pos) = self.caret_from_point(&Hit::SearchText, x, y) {
                    self.nav.top_mut().query.set_caret(pos, true);
                    self.invalidate();
                }
            }
            Drag::FieldText(i) => {
                if let Some(pos) = self.caret_from_point(&Hit::FieldText(i), x, y) {
                    self.with_field_text(i, |t| t.set_caret(pos, true));
                }
            }
        }
    }

    /// Byte offset in the text box `hit` nearest to (x, y).
    fn caret_from_point(&self, hit: &Hit, x: f32, y: f32) -> Option<usize> {
        let tb = self.text_boxes.iter().find(|b| &b.hit == hit)?;
        let opts = match tb.wrap {
            Some(_) => TextOpts::wrapped().line_height(1.45),
            None => TextOpts {
                ellipsis: false,
                ..Default::default()
            },
        };
        let h = if tb.wrap.is_some() {
            100_000.0
        } else {
            style::SEARCH_LINE
        };
        let l = self
            .fx
            .layout(&tb.text, tb.style, tb.wrap.unwrap_or(100_000.0), h, opts)
            .ok()?;
        let u = l.hit(x - tb.origin.0, y - tb.origin.1);
        let buf = match hit {
            Hit::SearchText => &self.nav.top().query,
            Hit::FieldText(i) => match &self.nav.top().body {
                Body::Form { fields, .. } => &fields.get(*i)?.text,
                _ => return None,
            },
            _ => return None,
        };
        Some(if tb.password {
            buf.byte_from_char(u as usize)
        } else {
            buf.byte_from_utf16(u)
        })
    }

    fn on_wheel(&mut self, px: i32, py: i32, delta: f32) {
        let (x, y) = self.to_dip(px, py);
        let dy = -delta / 120.0 * WHEEL_STEP;
        if self.hit_at(x, y) == Some(Hit::Detail) {
            self.detail_scroll = (self.detail_scroll + dy).max(0.0);
            self.invalidate();
            return;
        }
        let top = self.nav.top_mut();
        if let Body::Form { scroll, .. } = &mut top.body {
            *scroll += dy;
        } else {
            top.scroll += dy;
        }
        self.clamp_scroll();
        // Re-evaluate the hover under the (stationary) cursor after the next paint.
        self.invalidate();
    }
}

/// Apply a text-editing key to `buf`.
fn edit_text(buf: &mut TextBuf, vk: VIRTUAL_KEY, m: Mods, multiline: bool, password: bool, hwnd: HWND) -> Edit {
    let before = buf.text().len();
    let before_text_hash = buf.text().to_string();
    let mut handled = true;
    match vk {
        VK_LEFT => buf.move_left(m.shift, m.ctrl),
        VK_RIGHT => buf.move_right(m.shift, m.ctrl),
        VK_HOME => buf.home(m.shift, multiline && !m.ctrl),
        VK_END => buf.end(m.shift, multiline && !m.ctrl),
        VK_BACK => buf.backspace(m.ctrl),
        VK_DELETE => buf.delete(m.ctrl),
        _ if m.ctrl && !m.alt => match vk.0 {
            0x41 => buf.select_all(), // A
            0x43 => {
                // C
                if !password && buf.has_selection() {
                    let _ = commandeer_core::shell::set_clipboard_text(buf.selected_text());
                }
            }
            0x58 => {
                // X
                if !password && buf.has_selection() {
                    let _ = commandeer_core::shell::set_clipboard_text(buf.selected_text());
                    buf.insert("");
                }
            }
            0x56 => {
                // V
                if let Some(text) = crate::clipboard::get_text(hwnd) {
                    let text = if multiline {
                        text.replace("\r\n", "\n")
                    } else {
                        text.replace("\r\n", " ").replace(['\n', '\r'], " ")
                    };
                    buf.insert(&text);
                }
            }
            _ => handled = false,
        },
        _ => handled = false,
    }
    let changed = buf.text().len() != before || buf.text() != before_text_hash;
    Edit { handled, changed }
}
