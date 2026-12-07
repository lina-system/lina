/**
 * The frame channel is a private descriptor, and fd 1 is turned to stderr, so nothing that inherits
 * stdout (a worker thread, a child process, a native add-on) can put a byte into the pipe the core
 * reads as frames.
 */
import { dlopen, FFIType } from "bun:ffi";

/**
 * Returns a copy of fd 1 for frames and makes fd 1 a copy of stderr. Only `dup` and `dup2` are
 * called: neither takes variadic arguments, which `fcntl` would, so the call is the same on Linux
 * and macOS. The copy is not marked close-on-exec, so a child process holds it open without
 * knowing its number; the core ends the engine's whole process group.
 */
export function moveFramesOffStdout(): number {
	const candidates = process.platform === "darwin" ? ["libSystem.B.dylib"] : ["libc.so.6", "libc.so"];
	for (const candidate of candidates) {
		let frames: number;
		try {
			const libc = dlopen(candidate, {
				dup: { args: [FFIType.i32], returns: FFIType.i32 },
				dup2: { args: [FFIType.i32, FFIType.i32], returns: FFIType.i32 },
			});
			try {
				frames = libc.symbols.dup(1);
				if (frames >= 0 && libc.symbols.dup2(2, 1) < 0) frames = -1;
			} finally {
				libc.close();
			}
		} catch {
			continue;
		}
		if (frames < 0) throw new Error("dup could not move stdout to a private descriptor");
		return frames;
	}
	throw new Error("the C library could not be loaded to move stdout");
}
