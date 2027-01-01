//! Console-independent model of songs and instruments, and the project file.

pub mod edit;
pub mod history;
pub mod model;
pub mod project;
pub mod wav;

pub use edit::{Selection, notes_from_text, notes_to_text};
pub use history::{History, Touched};
pub use model::*;
