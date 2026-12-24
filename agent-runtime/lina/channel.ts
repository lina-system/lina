/**
 * Moves the frame pipe off fd 1 and redirects fd 1 to stderr so child/worker output cannot corrupt frames.
 * The frame pipe is the engine's alone: a program it starts could otherwise write frames to the core itself.
 */
import { dlopen, FFIType } from "bun:ffi";

const DARWIN = process.platform === "darwin";
/** `ioctl` request that makes a descriptor close-on-exec. It takes no third argument, which arm64 macOS would look for on the stack. */
const FIOCLEX = DARWIN ? 0x20006601 : 0x5451;
const PR_SET_DUMPABLE = 4;

const { i32, u64 } = FFIType;

/** Keeps other processes of the user from opening the engine's descriptors, its stdin included, through /proc. */
function closeProcEntry(library: string): boolean {
	const libc = dlopen(library, { prctl: { args: [i32, u64, u64, u64, u64], returns: i32 } });
	try {
		return libc.symbols.prctl(PR_SET_DUMPABLE, 0, 0, 0, 0) === 0;
	} finally {
		libc.close();
	}
}

export function moveFramesOffStdout(): number {
	const candidates = DARWIN ? ["libSystem.B.dylib"] : ["libc.so.6", "libc.so"];
	for (const candidate of candidates) {
		let frames: number;
		try {
			// First, while nothing has moved: a library that fails here is passed over, and the next one starts afresh.
			const closed = process.platform !== "linux" || closeProcEntry(candidate);
			const libc = dlopen(candidate, {
				dup: { args: [i32], returns: i32 },
				dup2: { args: [i32, i32], returns: i32 },
				ioctl: { args: [i32, u64], returns: i32 },
			});
			try {
				frames = libc.symbols.dup(1);
				if (frames >= 0 && (libc.symbols.ioctl(frames, FIOCLEX) < 0 || libc.symbols.dup2(2, 1) < 0)) frames = -1;
			} finally {
				libc.close();
			}
			if (!closed) frames = -1;
		} catch {
			continue;
		}
		if (frames < 0) throw new Error("stdout could not be moved to a private descriptor");
		return frames;
	}
	throw new Error("the C library could not be loaded to move stdout");
}
