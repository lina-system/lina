# The Python side of a code kernel (code-kernel.ts), run as `python3 -c <this file> <socket> <token>`.
# The main thread reads requests from the socket. Each cell runs on a thread of its own, and all share one `__main__`.
import sys

# `subprocess._fork_exec`, which records the programs of a cell, came with 3.11.
if sys.version_info < (3, 11):
    sys.exit("The kernel needs Python 3.11 or newer; python3 here is " + sys.version.split()[0])

# The working folder leads the path. A file there named like one of these modules must not take its place.
path = sys.path[:]
sys.path[:] = filter(None, path)
# `multiprocessing` is not among them: it keeps the `__main__` it first sees, which has to be the cells'.
import _posixsubprocess, ast, asyncio, ctypes, inspect, io, json, linecache, os, re, select, signal, socket
import subprocess, threading, time, traceback, types

sys.path[:] = path
# Python shows a deprecation warning only for code of `__main__`, which is the cells and not this file.
__name__ = "lina_kernel"

FRAME_CHARS = 32_768
# How long the watcher has to end a kernel whose engine is gone before the kernel does it itself. Provisional.
WATCHER_SECONDS = 5
# The programs of `multiprocessing` that serve every cell.
SHARED_HELPER = re.compile(rb"\b(?:resource_tracker|forkserver) import ")


class Cell:
    def __init__(self, id, send):
        self.id = id
        self.send = send
        self.lock = threading.RLock()
        self.pending = []
        self.pending_chars = 0
        self.running = False
        self.interrupted = False

    def write(self, text):
        if not text:
            return
        with self.lock:
            self.pending.append(text)
            self.pending_chars += len(text)
            if "\n" in text or self.pending_chars >= FRAME_CHARS:
                self.flush()

    def flush(self):
        with self.lock:
            if not self.pending:
                return
            text = "".join(self.pending)
            self.pending.clear()
            self.pending_chars = 0
            for start in range(0, len(text), FRAME_CHARS):
                self.send(type="out", id=self.id, text=text[start : start + FRAME_CHARS])


class Output(io.TextIOBase):
    """`sys.stdout` and `sys.stderr`: text goes to the cell whose thread, or a thread it started, wrote it."""

    encoding = "utf-8"
    errors = "replace"

    def __init__(self, process_stream):
        self.process_stream = process_stream
        self.buffer = Bytes(self)

    def write(self, text):
        cell = getattr(threading.current_thread(), "lina_cell", None)
        if cell is not None and cell.running:
            cell.write(text)
        else:
            self.process_stream.write(text)
            self.process_stream.flush()
        return len(text)

    def flush(self):
        cell = getattr(threading.current_thread(), "lina_cell", None)
        if cell is not None and cell.running:
            cell.flush()

    def fileno(self):
        return self.process_stream.fileno()

    def writable(self):
        return True


class Bytes(io.RawIOBase):
    def __init__(self, text):
        self.text = text

    def write(self, data):
        self.text.write(bytes(data).decode("utf-8", "replace"))
        return len(data)

    def writable(self):
        return True


def watch(kernel, connection, alive):
    """Ends the kernel with everything a cell started once the engine is gone; returns when the kernel ended first."""
    ends = select.poll()
    # No event is asked for: the end of the other side is always reported.
    ends.register(connection, 0)
    ends.register(alive, 0)
    if any(end == alive for end, _ in ends.poll()):
        return
    end_kernel(kernel)


def end_kernel(kernel):
    """Run beside the kernel: a stopped one starts nothing more. Its children go first, while their parent still names them."""
    os.kill(kernel, signal.SIGSTOP)
    try:
        end_children(kernel)
    finally:
        os.kill(kernel, signal.SIGKILL)
        try:
            os.killpg(kernel, signal.SIGKILL)
        except ProcessLookupError:
            pass


def apart(work):
    """Runs `work` in a process that is no child of this one, so a cell that waits for all of its children does not wait for it."""
    if (child := os.fork()) == 0:
        try:
            if os.fork() == 0:
                work()
        finally:
            os._exit(0)
    os.waitpid(child, 0)


def start_watcher(connection):
    """
    Starts `watch` in a process of its own, since a cell in a long C call lets no thread of the kernel run. Returns the
    descriptor whose end tells it that the kernel is gone.
    """
    kernel = os.getpid()
    alive, held = os.pipe()

    def watcher():
        os.close(held)
        os.closerange(0, 3)
        watch(kernel, connection.fileno(), alive)

    apart(watcher)
    os.close(alive)
    return held


def end_children(kernel, started=None):
    """
    Kills every process below the kernel, those in a group or a session of their own included; with `started`, only
    these children and what is below them. The caller is spared: in `apart` it is below the kernel until its parent ended.
    """
    children = {}
    for name in filter(str.isdigit, os.listdir("/proc")):
        try:
            # Bytes: Linux cuts a program's name at 15 of them, which can split a character.
            with open(f"/proc/{name}/stat", "rb") as stat:
                parent = int(stat.read().rpartition(b")")[2].split()[1])
        except OSError:
            continue
        children.setdefault(parent, []).append(int(name))
    below = [pid for pid in children.get(kernel, []) if started is None or pid in started]
    for pid in below:
        below.extend(children.get(pid, []))
    for pid in below:
        if pid == os.getpid():
            continue
        try:
            os.kill(pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass


def main():
    path, token = sys.argv[1:3]
    sys.argv = [""]
    connection = socket.socket(socket.AF_UNIX)
    # A socket address holds about 100 bytes, less than a run's temporary folder can take, so it is named from its folder.
    folder = os.getcwd()
    os.chdir(os.path.dirname(path))
    connection.connect(os.path.basename(path))
    os.chdir(folder)
    kernel = os.getpid()
    held = start_watcher(connection)

    def leave():
        """
        A forked child speaks for no cell: what it prints goes to the process's output. The connection's descriptor is
        closed itself, because `close` leaves it open while `requests` reads from it.
        """
        if connection.fileno() >= 0:
            threading.current_thread().lina_cell = None
            os.close(connection.detach())
            os.close(held)

    os.register_at_fork(after_in_child=leave)
    sending = threading.Lock()

    def send(**frame):
        line = json.dumps(frame).encode() + b"\n"
        with sending:
            connection.sendall(line)

    # Cells can redirect descriptor 1, so the marks that end a cell's process output go to a copy of it.
    marks = os.dup(1)
    main_module = types.ModuleType("__main__")
    sys.modules["__main__"] = main_module
    names = main_module.__dict__
    names["__builtins__"] = __builtins__
    sys.stdout, sys.stderr = Output(sys.__stdout__), Output(sys.__stderr__)

    start_thread = threading.Thread.start

    def start(thread):
        if not hasattr(thread, "lina_cell"):
            thread.lina_cell = getattr(threading.current_thread(), "lina_cell", None)
        start_thread(thread)

    threading.Thread.start = start
    # The running cell that started each child process.
    starters = {}

    def recorded(launch):
        def launch_for_cell(*args, **options):
            started = launch(*args, **options)
            cell = getattr(threading.current_thread(), "lina_cell", None)
            if cell is not None and cell.running:
                starters[started[0] if isinstance(started, tuple) else started] = cell
            return started

        return launch_for_cell

    for name in ("fork", "forkpty", "posix_spawn", "posix_spawnp"):
        setattr(os, name, recorded(getattr(os, name)))
    subprocess._fork_exec = recorded(subprocess._fork_exec)
    # `multiprocessing`, and packages like it, start their programs through this function itself.
    launch_helper = _posixsubprocess.fork_exec
    launch_worker = recorded(launch_helper)

    def fork_exec(args, *rest):
        shared = any(SHARED_HELPER.search(os.fsencode(arg)) for arg in args)
        return (launch_helper if shared else launch_worker)(args, *rest)

    _posixsubprocess.fork_exec = fork_exec
    cells = {}

    def evaluate(code):
        value = eval(code, names)
        return asyncio.run(value) if code.co_flags & inspect.CO_COROUTINE else value

    def execute(source, name):
        tree = ast.parse(source, name)
        slot = None
        if tree.body and isinstance(tree.body[-1], ast.Expr):
            last = tree.body[-1]
            # Unique per active tree so concurrent cells sharing `__main__` never collide.
            slot = f"__lina_cell_result_{id(tree)}__"
            tree.body[-1] = ast.copy_location(
                ast.Assign(targets=[ast.Name(id=slot, ctx=ast.Store())], value=last.value),
                last,
            )
            ast.fix_missing_locations(tree.body[-1])
        code = compile(tree, name, "exec", ast.PyCF_ALLOW_TOP_LEVEL_AWAIT, True)
        sentinel = object()
        try:
            evaluate(code)
        finally:
            value = names.pop(slot, sentinel) if slot is not None else sentinel
        if value is not sentinel and value is not None:
            names["_"] = value
            print(repr(value))

    def run(cell, source):
        name = f"<cell {cell.id}>"
        linecache.cache[name] = (len(source), None, source.splitlines(True), name)
        failure = None
        status = 0
        try:
            try:
                execute(source, name)
            finally:
                # Another thread can have held the lock when a cell forked, and in the child nobody lets go of it.
                if os.getpid() == kernel:
                    with cell.lock:
                        cells.pop(cell.id, None)
        except BaseException as error:
            status = 1
            if isinstance(error, SystemExit) and (error.code is None or isinstance(error.code, int)):
                status = (error.code or 0) & 0xFF
            # The kernel's own frames lead the traceback; the cell's start at the first frame of its code.
            frames = error.__traceback__
            while frames is not None and not frames.tb_frame.f_code.co_filename.startswith("<cell "):
                frames = frames.tb_next
            failure = "".join(traceback.format_exception(type(error), error, frames))
        if os.getpid() != kernel:
            # A forked child that ran on to the end of the cell: only the kernel reports the cell.
            if status:
                sys.__stderr__.write(failure)
            os._exit(status)
        started = {pid for pid, starter in list(starters.items()) if starter is cell}
        # Only now: killed under the cell, a worker could take a lock along that the cell's own cleanup waits for.
        if cell.interrupted and started:
            end_children(kernel, started)
        for pid in started:
            starters.pop(pid, None)
        cell.write(failure or "")
        cell.flush()
        cell.running = False
        send(type="done", id=cell.id, ok=failure is None)
        os.write(marks, f"\x18\n{token}:{cell.id}\n\x18".encode())

    def interrupt(cell):
        with cell.lock:
            if cells.get(cell.id) is cell:
                cell.interrupted = True
                ctypes.pythonapi.PyThreadState_SetAsyncExc(
                    ctypes.c_ulong(cell.thread.ident), ctypes.py_object(KeyboardInterrupt)
                )

    send(type="ready", pid=os.getpid())
    with connection.makefile("r", encoding="utf-8") as requests:
        for line in requests:
            request = json.loads(line)
            if request["type"] == "run":
                cell = Cell(request["id"], send)
                cell.running = True
                cell.thread = threading.Thread(target=run, args=(cell, request["code"]), name=cell.id, daemon=True)
                cell.thread.lina_cell = cell
                cells[cell.id] = cell
                cell.thread.start()
            elif (cell := cells.get(request["id"])) is not None:
                interrupt(cell)
    # The engine is gone, and the watcher ends this process with everything below it. A cell can have ended the watcher.
    time.sleep(WATCHER_SECONDS)
    apart(lambda: end_kernel(kernel))
    signal.pause()


main()
