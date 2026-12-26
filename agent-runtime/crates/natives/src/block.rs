//! Resolve enclosing syntactic block boundaries (tree-sitter).

use napi::bindgen_prelude::*;
use napi_derive::napi;

use crate::task;

#[napi(object)]
pub struct BlockParseOptions {
	pub code: String,
	pub lang: Option<String>,
	pub path: Option<String>,
}

/// Parse `options.code` into the shared tree cache on the native blocking pool.
#[napi]
pub fn warm_block_parse(options: BlockParseOptions) -> task::Promise<()> {
	task::blocking("block.warm_parse", (), move |_| {
		lina_agent_runtime_ast::block::warm_parse(
			&options.code,
			options.lang.as_deref(),
			options.path.as_deref(),
		)
		.map_err(|error| Error::from_reason(error.to_string()))
	})
}

#[napi(object)]
pub struct LineRange {
	pub start_line: u32,
	pub end_line:   u32,
}

#[napi(object)]
pub struct EnclosingBoundaryOptions {
	pub code:   String,
	pub lang:   Option<String>,
	pub path:   Option<String>,
	pub ranges: Vec<LineRange>,
}

/// Matching-bracket context for an arbitrary tree-sitter language.
#[napi]
pub fn enclosing_block_boundaries(options: EnclosingBoundaryOptions) -> Result<Option<Vec<u32>>> {
	lina_agent_runtime_ast::block::enclosing_block_boundaries(
		lina_agent_runtime_ast::block::EnclosingBoundaryOptions {
			code:   options.code,
			lang:   options.lang,
			path:   options.path,
			ranges: options
				.ranges
				.into_iter()
				.map(|range| lina_agent_runtime_ast::block::LineRange {
					start_line: range.start_line,
					end_line:   range.end_line,
				})
				.collect(),
		},
	)
	.map_err(|error| Error::from_reason(error.to_string()))
}
