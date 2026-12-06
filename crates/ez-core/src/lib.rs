//! ez-core: the UI-independent heart of the editor.
//!
//! Nothing in this crate knows about terminals, ratatui, Vim or mouse input.
//! Interaction engines (`ez-input`) and front-ends (`ez-tui`) drive it through
//! [`Document::apply`], [`Selection`] and the pure functions in [`movement`]
//! and [`textobject`].

pub mod document;
pub mod fold;
pub mod history;
pub mod key;
pub mod movement;
pub mod register;
pub mod search;
pub mod selection;
pub mod text;
pub mod textobject;
pub mod transaction;

pub use document::{DocId, Document};
pub use key::{Key, KeyCode, Mods};
pub use regex;
pub use register::{Clipboard, Registers};
pub use ropey::Rope;
pub use selection::{Range, Selection};
pub use transaction::{Change, Transaction};
