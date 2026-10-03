//! The taggart language server: diagnostics, highlighting, hover,
//! completion and navigation for `.tg`, `.tgr` and `.suite` files.

pub mod analysis;
pub mod dialect;
pub mod line_index;
pub mod live;
pub mod server;

pub use server::serve;
