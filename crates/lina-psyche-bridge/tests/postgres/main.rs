// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The stores on a real PostgreSQL 18. The default test run leaves them out. To run them, set
//!
//! - `LINA_TEST_POSTGRES` to the `postgres://` connection of a superuser over TCP on this
//!   computer. Each test creates a database of its own there and drops it.
//! - `LINA_TEST_PROGRAMS` to the folder that has PostgreSQL's `bin`, for the server LINA runs.
//!
//! and add `--features postgres-tests`.
#![cfg(unix)]

mod actions;
#[allow(dead_code)]
#[path = "../../../lina-api/tests/server/alert_histories.rs"]
mod alert_histories;
mod alerts;
mod backend;
mod backend_props;
mod browser;
#[allow(dead_code)]
#[path = "../../../lina-api/tests/server/common.rs"]
mod common;
#[allow(dead_code)]
#[path = "../../../lina-api/tests/server/actions.rs"]
mod goal_actions;
mod home;
mod journal;
mod local;
#[allow(dead_code)]
#[path = "../../../lina-api/tests/server/machines.rs"]
mod machines;
mod messages;
#[allow(dead_code)]
mod model;
mod research;
mod restored;
mod restored_mails;
mod roles;
mod runtime;
mod screen;
#[allow(dead_code)]
#[path = "../../../lina-api/tests/server/settings.rs"]
mod settings;
#[allow(dead_code)]
mod site;
mod support;
mod withdrawal;
mod workers;
