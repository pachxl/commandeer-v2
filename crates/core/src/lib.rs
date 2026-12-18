//! Shared contract for every Commandeer v2 crate.
//!
//! Feature crates (`system`, `scripts`, `screenshot`, `usage`, …) produce
//! [`Item`]s, [`Step`]s and [`Panel`]s; the `ui` crate renders them and runs
//! their callbacks; the `app` crate wires everything together. Nothing in this
//! crate draws or owns a window.
//!
//! Threading model: the palette lives on the main (UI) thread. Every callback
//! stored in the model (`ActionFn`, `LoadFn`, `Provider::commands`,
//! `Panel::refresh`, …) is invoked by the UI **on a worker thread** and may
//! block (spawn processes, call COM, do HTTP). Callbacks talk back to the UI
//! only through [`Ctx`].

#![allow(clippy::type_complexity)]

mod builtin_themes;
pub mod config;
pub mod ctx;
pub mod model;
pub mod paths;
pub mod shell;
pub mod theme;

pub use config::{Config, ConfigStore};
pub use ctx::{Ctx, NullUi, ToastKind, UiHandle};
pub use model::*;
pub use theme::{Color, Theme};
