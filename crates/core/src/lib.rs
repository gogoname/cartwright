//! Console-independent model of songs and instruments, and the project file.

pub mod edit;
pub mod model;
pub mod project;
pub mod wav;

pub use edit::{Selection, notes_from_text, notes_to_text};
pub use model::*;
