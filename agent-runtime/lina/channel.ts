/** Moves the frame pipe off fd 1 and redirects fd 1 to stderr so child/worker output cannot corrupt frames. */
import { dlopen, FFIType } from "bun:ffi";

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
