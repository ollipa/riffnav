//! The syntax definitions and themes, from bat by way of the two-face crate. The test
//! in `legacy.rs` makes the files, and `licenses.md` has their licenses.

use serde::{Deserialize, Serialize};

use super::dumps;
use super::highlighting::Theme;
use super::parsing::SyntaxSet;

#[derive(Serialize, Deserialize)]
pub struct Themes {
    pub github: Theme,
    pub one_half_dark: Theme,
}

/// The syntaxes, for lines that end in a newline. Each is only unpacked once used.
pub fn syntaxes() -> SyntaxSet {
    let bytes = include_bytes!("assets/syntaxes.bin");
    dumps::from_uncompressed_data(bytes).expect("the bundled syntaxes load")
}

pub fn themes() -> Themes {
    dumps::from_binary(include_bytes!("assets/themes.bin"))
}
