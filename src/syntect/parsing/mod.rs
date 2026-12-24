//! Everything about parsing text into text annotated with scopes.
//!
//! The most important struct here is [`SyntaxSet`], check out the docs for that.
//!
//! [`SyntaxSet`]: struct.SyntaxSet.html

mod ascii;
mod parser;
pub mod regex;
mod required;
mod scope;
pub mod syntax_definition;
mod syntax_set;

pub use self::parser::*;
pub use self::syntax_set::*;

pub use self::scope::*;
