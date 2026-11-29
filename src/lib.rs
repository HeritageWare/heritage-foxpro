//! An independent Visual FoxPro interpreter and read-only table tooling.

mod formats;
mod runtime;
pub mod sql;
pub mod text;

pub use formats::vfp::{dbf, forms, project};
pub use runtime::{data_session, prg};
