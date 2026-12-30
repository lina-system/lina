// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The stores on a real PostgreSQL 18. The default test run leaves them out. To run them, set
//!
//! - `LINA_TEST_POSTGRES` to the `postgres://` connection of a superuser over TCP on this
//!   computer. Each test creates a database of its own there and drops it.
//! - `LINA_TEST_PROGRAMS` to the folder that has PostgreSQL's `bin`, for the server LINA runs.
//!
//! and add `--features postgres-tests`.
#![cfg(unix)]

#[allow(dead_code)]
#[path = "../../../lina-api/tests/server/common.rs"]
mod common;
mod home;
mod journal;
mod local;
mod messages;
#[allow(dead_code)]
mod model;
#[allow(dead_code)]
#[path = "../../../../apps/lina-core/tests/common/mod.rs"]
mod programs;
mod research;
mod roles;
mod runtime;
#[allow(dead_code)]
mod site;
mod support;
mod withdrawal;
