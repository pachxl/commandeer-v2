use std::sync::Arc;

use crate::config::ConfigStore;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

/// Commands the UI accepts from any thread. Implemented by the `ui` crate;
/// every method must be cheap and non-blocking (post a message and return).
pub trait UiHandle: Send + Sync {
    fn toast(&self, message: &str, kind: ToastKind);
    fn show(&self);
    fn hide(&self);
    fn toggle(&self);
    /// Re-query providers (root) / re-run the current step's loader.
    fn reload(&self);
    /// Re-read theme, scale and transparency from the config and repaint.
    fn apply_appearance(&self);
    /// Temporarily render with another theme (`None` = back to the configured one).
    fn preview_theme(&self, theme: Option<&str>);
    /// Deep link: show the palette and navigate to the root item `id` —
    /// select it, or open its step if it is a folder/step item. Never runs a leaf action.
    fn navigate_to(&self, id: &str);
}

/// Handed to every callback.
#[derive(Clone)]
pub struct Ctx {
    pub config: ConfigStore,
    pub ui: Arc<dyn UiHandle>,
}

impl Ctx {
    pub fn new(config: ConfigStore, ui: Arc<dyn UiHandle>) -> Self {
        Ctx { config, ui }
    }
    pub fn toast(&self, message: impl AsRef<str>, kind: ToastKind) {
        self.ui.toast(message.as_ref(), kind);
    }
    pub fn info(&self, message: impl AsRef<str>) {
        self.toast(message, ToastKind::Info);
    }
    pub fn success(&self, message: impl AsRef<str>) {
        self.toast(message, ToastKind::Success);
    }
    pub fn error(&self, message: impl AsRef<str>) {
        self.toast(message, ToastKind::Error);
    }
}

/// A `UiHandle` that does nothing — for tests and headless tools.
pub struct NullUi;

impl UiHandle for NullUi {
    fn toast(&self, _: &str, _: ToastKind) {}
    fn show(&self) {}
    fn hide(&self) {}
    fn toggle(&self) {}
    fn reload(&self) {}
    fn apply_appearance(&self) {}
    fn preview_theme(&self, _: Option<&str>) {}
    fn navigate_to(&self, _: &str) {}
}
