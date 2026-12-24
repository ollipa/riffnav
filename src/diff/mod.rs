mod model;
mod parser;
pub mod path;
mod rows;
#[cfg(test)]
pub mod testing;

pub use model::{FileDiff, FileStatus, Hunk};
pub use parser::{change_identity, hunks, parse, strip_ansi};
pub use rows::{
    Row, RowKind, RowWalk, change_ids, change_runs, combined_modes, has_changes, notes, rows,
};
