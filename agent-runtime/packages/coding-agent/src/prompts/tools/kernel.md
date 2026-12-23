Runs a cell of Python or JavaScript in a kernel that keeps its objects between cells.
Load data once, then work on it over several calls; print only what you need to see. For a single program or shell work use `bash`.

- One kernel per language. Imports, variables and functions stay defined until its generation changes. Files are shared with `bash`; shell variables are not.
- The last expression's value is shown. Top-level `await` works.
- Python runs as `python3` with the packages the machine has. JavaScript (TypeScript syntax allowed) runs in Bun; `import`, `require`, `Bun.*` work.
- A result ends with the cell's id, how it ended and the kernel's generation. A higher generation is a new, empty kernel: define what you need again.
- A call returns after {{detachSeconds}}s at most. A cell that needs longer is detached and keeps running up to `timeout` (default {{defaultTimeout}}s, at most {{maxTimeout}}s); its result arrives by itself after a later tool call.

Actions:
- `run` (default): `language` and `code`.
- `wait`: up to {{detachSeconds}}s for `cell`, or for every detached cell without one. Use it only when nothing else is left to do: cells end when you finish.
- `cancel`: ends `cell`. Python cells are interrupted; a JavaScript cell, or a Python cell that does not react, takes its kernel with it. The programs the cell started end with it, as after a time limit; those of a cell that ended by itself keep running with the kernel.
- `restart`: ends the kernel of `language` with its running cells.
- `status`: lists kernels and cells.

Cells you send in one message run at the same time, {{maxRunning}} at once over both languages, and share one set of names:
- They start in order, but none waits for another. Put code that needs an earlier cell's objects in the same cell or in a later message.
- The last assignment to a name wins. Python cells are threads of one process: guard a shared object that several cells change with a `threading.Lock`. JavaScript cells take turns at each `await`; one that never awaits holds up the others.
- Results come back in the order you sent the cells.

Each kernel may allocate {{memoryMb}} MB, past which Python raises `MemoryError` and JavaScript a `RangeError`, and use {{cpuSeconds}}s of processor time, past which it ends.
