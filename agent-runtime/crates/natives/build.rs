use std::{env, fs, path::PathBuf};

fn main() {
	napi_build::setup();
	if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
		let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
		let exports = out_dir.join("exports.map");
		// Export only N-API entrypoints so internal Rust/C/wasmtime symbols stay
		// local, shrinking `.dynsym`/`.rela.dyn` and avoiding PLT interposition.
		fs::write(&exports, "{ global: napi_register_module_v1; local: *; };\n")
			.expect("write exports.map");
		println!("cargo:rustc-cdylib-link-arg=-Wl,-Bsymbolic");
		println!("cargo:rustc-cdylib-link-arg=-Wl,--exclude-libs,ALL");
		println!("cargo:rustc-cdylib-link-arg=-Wl,--version-script={}", exports.display());
	}
	if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
		// Without an explicit install name, ld64 records cargo's build-dir path,
		// which varies per build (and per Nix sandbox).
		println!("cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/libpi_natives.dylib");
	}
}
