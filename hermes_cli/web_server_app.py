"""HTTP lifespan: the background readers and writers the app's routes answer from."""

from contextlib import asynccontextmanager
import logging

from fastapi import FastAPI

logger = logging.getLogger("hermes_cli.web_server")


def _start_push():
    """The lina#244 push sender -> its stop. An optional feature never stops the web server: a sender that cannot
    start leaves push off with one warning, and its stop never raises into the lifespan's teardown."""
    try:
        from hermes_cli.lina_push_watch import start

        stop = start()
    except Exception:
        logger.warning("push: off, the sender did not start", exc_info=True)
        return lambda: None

    def stop_quietly() -> None:
        try:
            stop()
        except Exception:
            logger.warning("push: the sender did not stop cleanly", exc_info=True)
    return stop_quietly


def _start_hermes_board():
    """The lina#533 Hermes board reader -> its stop: the first pass starts with the server, not on the app's first
    request. Optional like push: one that cannot start leaves the source to start on its first read."""
    from hermes_cli.config_backend import ConfigBackendUnavailable
    try:
        from hermes_cli.lina_board_hermes import start

        stop = start()
    except (Exception, ConfigBackendUnavailable):
        logger.warning("hermes board: the reader did not start with the server", exc_info=True)
        return lambda: None

    def stop_quietly() -> None:
        try:
            stop()
        except Exception:
            logger.warning("hermes board: the reader did not stop cleanly", exc_info=True)
    return stop_quietly


def _start_board_lines():
    """The board lines writer (lina#151) of the standalone web server -> its stop: the Hermes board reader runs only
    here, so only a writer here has the connected board's cards (``lina_board_plain.hermes_card_sources``). The
    gateway and the worker service run one too; the shared ``plain`` lock keeps one pass writing at a time. Under a
    gateway the app runs in its process, whose writer already has them. A writer that cannot start is one warning."""
    import threading

    stop = threading.Event()
    try:
        from hermes_cli.lina_board_plain import start_writer
        from hermes_cli.lina_deps import lina_root
        from hermes_cli.worker import settings

        start_writer(settings.root(lina_root()), stop)
    except Exception:
        logger.warning("board lines: the writer did not start with the server", exc_info=True)
    return stop.set


def _warm_board() -> None:
    """lina#584: the board's outside reads start with the server, so the first sign-in is served from them."""
    try:
        from hermes_cli.lina_board import warm

        warm()
    except Exception:
        logger.warning("board: the read at server start did not start", exc_info=True)


@asynccontextmanager
async def app_lifespan(app: FastAPI):
    """The standalone server runs the board lines writer too; under a gateway the app runs in its process, whose
    writer already has the connected board's cards (``_start_board_lines``)."""
    standalone = getattr(app.state, "gateway_runner", None) is None
    stop_push = _start_push()
    stop_hermes_board = _start_hermes_board()
    stop_board_lines = _start_board_lines() if standalone else (lambda: None)
    _warm_board()

    try:
        yield
    finally:
        stop_push()
        stop_board_lines()
        stop_hermes_board()
