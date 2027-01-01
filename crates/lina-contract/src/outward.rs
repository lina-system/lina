// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! An act outside LINA as the owner approves it and as an adapter carries it out. Whether it may
//! happen is decided in `lina-permissions`.

mod account;
mod act;
pub mod id;
mod send;

pub use account::*;
pub use act::*;
pub use send::*;
