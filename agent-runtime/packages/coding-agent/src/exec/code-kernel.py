# The Python side of a code kernel (code-kernel.ts), run as `python3 -c <this file> <socket> <token>`.
# The main thread reads requests from the socket. Each cell runs on a thread of its own, and all share one `__main__`.
import ast, asyncio, ctypes, inspect, io, json, linecache, os, signal, socket, sys, threading, traceback, types

FRAME_CHARS = 32_768


class Cell:
    def __init__(self, id, send):
        self.id = id
        self.send = send
        self.lock = threading.RLock()
        self.pending = []
        self.running = False

    def write(self, text):
        with self.lock:
            self.pending.append(text)
            if "\n" in text or len(text) >= FRAME_CHARS:
                self.flush()

    def flush(self):
        with self.lock:
            text = "".join(self.pending)
            self.pending.clear()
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


def end_children():
    """Kills every process below this one, those in a group or a session of their own included."""
    children = {}
    for name in filter(str.isdigit, os.listdir("/proc")):
        try:
            with open(f"/proc/{name}/stat") as stat:
                parent = int(stat.read().rpartition(")")[2].split()[1])
        except OSError:
            continue
        children.setdefault(parent, []).append(int(name))
    below = children.get(os.getpid(), [])
    for pid in below:
        below.extend(children.get(pid, []))
    for pid in below:
        try:
            os.kill(pid, signal.SIGKILL)
        except ProcessLookupError:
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
    # A forked child must not hold the connection open past the kernel's end.
    os.register_at_fork(after_in_child=connection.close)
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
    cells = {}

    def evaluate(code):
        value = eval(code, names)
        return asyncio.run(value) if code.co_flags & inspect.CO_COROUTINE else value

    def execute(source, name):
        tree = ast.parse(source, name)
        last = ast.Expression(tree.body.pop().value) if tree.body and isinstance(tree.body[-1], ast.Expr) else None
        await_allowed = ast.PyCF_ALLOW_TOP_LEVEL_AWAIT
        evaluate(compile(tree, name, "exec", await_allowed, True))
        if last is not None:
            value = evaluate(compile(last, name, "eval", await_allowed, True))
            if value is not None:
                names["_"] = value
                print(repr(value))

    def run(cell, source):
        name = f"<cell {cell.id}>"
        linecache.cache[name] = (len(source), None, source.splitlines(True), name)
        ok = True
        try:
            try:
                execute(source, name)
            finally:
                with cell.lock:
                    cells.pop(cell.id, None)
        except BaseException as error:
            ok = False
            # The kernel's own frames lead the traceback; the cell's start at the first frame of its code.
            frames = error.__traceback__
            while frames is not None and not frames.tb_frame.f_code.co_filename.startswith("<cell "):
                frames = frames.tb_next
            cell.write("".join(traceback.format_exception(type(error), error, frames)))
        cell.flush()
        cell.running = False
        send(type="done", id=cell.id, ok=ok)
        os.write(marks, f"{token}:{cell.id}\n".encode())

    def interrupt(cell):
        with cell.lock:
            if cells.get(cell.id) is cell:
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
    # The engine is gone: nothing a cell started may outlive it. The children go first, while their parent still names them.
    end_children()
    try:
        os.killpg(os.getpid(), signal.SIGKILL)
    except ProcessLookupError:
        os._exit(0)


main()
