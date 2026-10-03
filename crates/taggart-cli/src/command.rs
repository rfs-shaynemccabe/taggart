//! Commands: one per block, `:`-prefixed, or claim text to write. The table
//! and the parser are `taggart_syntax::session`'s, shared with the language
//! server.

pub use taggart_syntax::session::{parse, Command, ViewArg, HELP};
