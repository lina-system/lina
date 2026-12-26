//! napi shim for the `lina-agent-runtime-iso` PAL.
//!
//! `IsoError::Unavailable` is serialised with the `ISO_UNAVAILABLE:` prefix so
//! TS callers can distinguish a missing backend from a hard failure.

use lina_agent_runtime_iso::{BackendKind, IsoError, IsolationBackend};
use napi::bindgen_prelude::*;
use napi_derive::napi;

use crate::{js, task};

const ISO_UNAVAILABLE_PREFIX: &str = "ISO_UNAVAILABLE:";
const ISO_UNAVAILABLE_WITH_LEADING_SPACE: &str = " ISO_UNAVAILABLE:";

/// Isolation backend identifier. Numeric so JS switches without string
/// compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[napi]
pub enum IsoBackendKind {
	Apfs              = 0,
	Btrfs             = 1,
	Zfs               = 2,
	LinuxReflink      = 3,
	Overlayfs         = 4,
	WindowsBlockClone = 5,
	Projfs            = 6,
	Rcopy             = 7,
}

/// Outcome of [`iso_resolve`].
#[napi(object)]
pub struct IsoResolveResult {
	pub kind:       IsoBackendKind,
	pub candidates: Vec<IsoBackendKind>,
	pub fell_back:  bool,
	pub reason:     Option<String>,
}

/// Pick the best backend available right now; probes run off the JS thread.
#[napi]
pub fn iso_resolve(preferred: Option<IsoBackendKind>) -> task::Promise<IsoResolveResult> {
	task::blocking("iso.resolve", (), move |_| {
		let resolution = lina_agent_runtime_iso::resolve(preferred.map(from_napi_kind));
		Ok(IsoResolveResult {
			kind:       to_napi_kind(resolution.kind),
			candidates: resolution
				.candidates
				.into_iter()
				.map(to_napi_kind)
				.collect(),
			fell_back:  resolution.fell_back,
			reason:     resolution.reason,
		})
	})
}

/// Materialise `merged` as a writable view of `lower` using the requested
/// backend (`kind` defaults to the platform-native backend).
#[napi]
pub async fn iso_start(kind: Option<IsoBackendKind>, lower: String, merged: String) -> Result<()> {
	let resolved = kind.map_or_else(BackendKind::native, from_napi_kind);
	let lower_path = std::path::PathBuf::from(lower);
	let merged_path = std::path::PathBuf::from(merged);
	tokio::task::spawn_blocking(move || {
		lina_agent_runtime_iso::backend(resolved).start(&lower_path, &merged_path)
	})
	.await
	.map_err(|err| Error::from_reason(format!("iso_start join: {err}")))?
	.map_err(to_napi_error)
}

/// Tear down a previously started backend at `merged`.
#[napi]
pub async fn iso_stop(kind: Option<IsoBackendKind>, merged: String) -> Result<()> {
	let resolved = kind.map_or_else(BackendKind::native, from_napi_kind);
	let merged_path = std::path::PathBuf::from(merged);
	tokio::task::spawn_blocking(move || lina_agent_runtime_iso::backend(resolved).stop(&merged_path))
		.await
		.map_err(|err| Error::from_reason(format!("iso_stop join: {err}")))?
		.map_err(to_napi_error)
}

/// True if `message` is an error message produced by [`IsoError::Unavailable`].
#[napi]
pub fn iso_is_unavailable_error(message: napi::JsString) -> Result<bool> {
	let message = js::utf8(message)?;
	Ok(message.starts_with(ISO_UNAVAILABLE_PREFIX)
		|| message.contains(ISO_UNAVAILABLE_WITH_LEADING_SPACE))
}

pub(crate) const fn to_napi_kind(kind: BackendKind) -> IsoBackendKind {
	match kind {
		BackendKind::Apfs => IsoBackendKind::Apfs,
		BackendKind::Btrfs => IsoBackendKind::Btrfs,
		BackendKind::Zfs => IsoBackendKind::Zfs,
		BackendKind::LinuxReflink => IsoBackendKind::LinuxReflink,
		BackendKind::Overlayfs => IsoBackendKind::Overlayfs,
		BackendKind::WindowsBlockClone => IsoBackendKind::WindowsBlockClone,
		BackendKind::Projfs => IsoBackendKind::Projfs,
		BackendKind::Rcopy => IsoBackendKind::Rcopy,
	}
}

pub(crate) const fn from_napi_kind(kind: IsoBackendKind) -> BackendKind {
	match kind {
		IsoBackendKind::Apfs => BackendKind::Apfs,
		IsoBackendKind::Btrfs => BackendKind::Btrfs,
		IsoBackendKind::Zfs => BackendKind::Zfs,
		IsoBackendKind::LinuxReflink => BackendKind::LinuxReflink,
		IsoBackendKind::Overlayfs => BackendKind::Overlayfs,
		IsoBackendKind::WindowsBlockClone => BackendKind::WindowsBlockClone,
		IsoBackendKind::Projfs => BackendKind::Projfs,
		IsoBackendKind::Rcopy => BackendKind::Rcopy,
	}
}

fn to_napi_error(err: IsoError) -> Error {
	match err {
		IsoError::Unavailable(msg) => Error::from_reason(format!("{ISO_UNAVAILABLE_PREFIX} {msg}")),
		IsoError::Other(msg) => Error::from_reason(msg),
	}
}

#[allow(dead_code, reason = "compile-time check that the trait stays dyn-compatible")]
fn _assert_backend_object_safe() {
	let _: &dyn IsolationBackend = lina_agent_runtime_iso::default_backend();
}
