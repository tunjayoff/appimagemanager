//! The Elm-style core of the GUI.
//!
//! Widgets only send [`msg::Msg`]. The main loop feeds each message to [`model::Model::update`],
//! which is pure and returns what to redraw ([`msg::Change`]) and what to run in the background
//! ([`msg::Effect`]).

pub mod draft;
pub mod effects;
pub mod error_text;
pub mod install;
pub mod model;
pub mod msg;
pub mod update;
pub mod view_model;

#[cfg(test)]
mod tests;
