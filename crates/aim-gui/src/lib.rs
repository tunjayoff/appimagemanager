//! Native GTK4 + Libadwaita GUI crate for AppImage Manager v2.
//!
//! - [`state`]: the model, the pure update function and background effects
//! - [`shell`]: the window, navigation and the main loop
//! - [`pages`], [`dialogs`], [`widgets`]: views that render the model and send messages

mod app;
mod dialogs;
mod pages;
mod runtime;
mod shell;
mod state;
mod widgets;

pub use app::run;
