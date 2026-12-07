//! The rules that decide what a terminal command, a file read and a file write may do.
//!
//! No tool and no model live here: the tools ask, these rules answer. The write rules also hold the checked write
//! itself, so the file that was judged is the file that is written.

pub(crate) mod command;
pub(crate) mod read;
pub(crate) mod write;
