/**
 * Moves the frame pipe off fd 1 and redirects fd 1 to stderr so child/worker output cannot corrupt frames.
 * The private copy is close-on-exec: a program the engine starts could otherwise write frames to the core itself.
 */
import { dlopen, FFIType } from "bun:ffi";
import * as fs from "node:fs";

/** Linux `fcntl` command: duplicate onto the lowest free descriptor from the third argument up, close-on-exec. */
const F_DUPFD_CLOEXEC = 1030;

export function moveFramesOffStdout(): number {
	const darwin = process.platform === "darwin";
	const candidates = darwin ? ["libSystem.B.dylib"] : ["libc.so.6", "libc.so"];
	for (const candidate of candidates) {
		let frames: number;
		try {
			const libc = dlopen(candidate, {
				fcntl: { args: [FFIType.i32, FFIType.i32, FFIType.i32], returns: FFIType.i32 },
				dup2: { args: [FFIType.i32, FFIType.i32], returns: FFIType.i32 },
			});
			try {
				// Linux cannot open a socket through /dev/fd. On arm64 macOS `fcntl` takes its third argument on the stack,
				// out of reach of this signature, but opening /dev/fd/1 duplicates it, and Bun opens close-on-exec.
				frames = darwin
					? fs.openSync("/dev/fd/1", fs.constants.O_WRONLY)
					: libc.symbols.fcntl(1, F_DUPFD_CLOEXEC, 3);
				if (frames >= 0 && libc.symbols.dup2(2, 1) < 0) frames = -1;
			} finally {
				libc.close();
			}
		} catch {
			continue;
		}
		if (frames < 0) throw new Error("stdout could not be moved to a private descriptor");
		return frames;
	}
	throw new Error("the C library could not be loaded to move stdout");
}
