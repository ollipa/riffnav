//! The parts of [syntect](https://github.com/trishume/syntect) riffnav uses, copied
//! from ahead of its latest release for a much faster parser. See `README.md` here for
//! what was changed and how to update it.

// Kept close to syntect's own code, so that its later fixes are easy to bring over.
#![allow(clippy::all, dead_code)]

mod assets;
mod dumps;
mod easy;
pub mod highlighting;
#[cfg(test)]
mod legacy;
pub mod parsing;

pub use assets::{Themes, syntaxes, themes};
pub use easy::ScopeRangeIterator;
