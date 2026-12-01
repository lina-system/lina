"""Arithmetic contract of the shared send-path image-eviction policy (#113517).

The outbound pass (``context_compressor.evict_stale_outbound_tool_images``) translates its message
shape into ``(carrier blocks newest-first, reserved)`` and calls this one function; the shape tests in
``test_outbound_stale_vision.py`` / ``test_computer_use.py`` cover the translation, this file covers
the numbers once.
"""

from __future__ import annotations

import base64

import pytest

from agent.image_eviction_policy import (
    IMAGE_EVICTION_BATCH,
    OUTBOUND_IMAGE_FLOOR,
    OUTBOUND_IMAGE_LIMIT,
    outbound_image_retire_count,
)
import itertools

MB = 1_000_000

# Anthropic's >20-images stricter per-side cap in px. Kept as a literal, not an import, so the
# two invariants below still run (and fail) against the pre-change policy module.
MANY_IMAGE_CAP_PX = 2000


def _png_data_url(width: int, height: int) -> str:
    """A data URL whose PNG IHDR declares ``width`` x ``height``.

    Only the 24 bytes a header-only reader inspects are needed, which is exactly the contract
    the policy relies on: classifying a request must not decode whole payloads.
    """
    ihdr = "IHDR".encode("ascii") + width.to_bytes(4, "big") + height.to_bytes(4, "big") + b"\x08\x06\x00\x00\x00"
    raw = b"\x89PNG\r\n\x1a\n" + len(ihdr).to_bytes(4, "big") + ihdr
    return "data:image/png;base64," + base64.b64encode(raw).decode("ascii")


def _screenshot_tool_messages(n: int, url: str) -> list[dict]:
    """``n`` OpenAI-shaped tool results, one image block each."""
    messages: list[dict] = []
    for i in range(n):
        messages.append(
            {
                "role": "tool",
                "tool_call_id": f"call_{i}",
                "content": [
                    {"type": "text", "text": f"shot {i}"},
                    {"type": "image_url", "image_url": {"url": url}},
                ],
            }
        )
    return messages


def _wire_tool_results(n: int, url: str) -> list[dict]:
    """``n`` Anthropic wire user-turns, each carrying one image ``tool_result``."""
    data = url.split(",", 1)[1]
    result: list[dict] = [{"role": "user", "content": [{"type": "text", "text": "start"}]}]
    for i in range(n):
        result.append({"role": "assistant", "content": [{"type": "text", "text": f"shot {i}"}]})
        result.append(
            {
                "role": "user",
                "content": [
                    {
                        "type": "tool_result",
                        "tool_use_id": f"t{i}",
                        "content": [
                            {
                                "type": "image",
                                "source": {"type": "base64", "media_type": "image/png", "data": data},
                            }
                        ],
                    }
                ],
            }
        )
    return result


def _wire_image_blocks(result: list[dict]) -> int:
    return sum(
        1
        for msg in result
        for block in (msg.get("content") if isinstance(msg.get("content"), list) else [])
        for inner in (block.get("content") if block.get("type") == "tool_result" else [block])
        if isinstance(inner, dict) and inner.get("type") == "image"
    )


@pytest.mark.parametrize(
    ("blocks", "reserved", "sizes", "reserved_bytes", "expected"),
    [
        # at the limit: append-only, nothing rewritten
        ([1] * OUTBOUND_IMAGE_LIMIT, 0, None, 0, 0),
        # one over: exactly one batch
        ([1] * (OUTBOUND_IMAGE_LIMIT + 1), 0, None, 0, IMAGE_EVICTION_BATCH),
        # still within the first window after a batch: same retire count (frontier holds)
        ([1] * (OUTBOUND_IMAGE_LIMIT + IMAGE_EVICTION_BATCH), 0, None, 0, IMAGE_EVICTION_BATCH),
        # second window: two batches, never a fixed single batch
        ([1] * (OUTBOUND_IMAGE_LIMIT + IMAGE_EVICTION_BATCH + 1), 0, None, 0, 2 * IMAGE_EVICTION_BATCH),
        # one carrier breaching alone: fixable, floor yields
        ([OUTBOUND_IMAGE_LIMIT + 5], 0, None, 0, 1),
        # four 10-block carriers: retire until it fits, not everything
        ([10, 10, 10, 10], 0, None, 0, 2),
        # uploads alone breach: unfixable, shelter the floor, retire only whole batches
        ([1] * 5, OUTBOUND_IMAGE_LIMIT + 1, None, 0, 0),
        ([1] * (OUTBOUND_IMAGE_FLOOR + IMAGE_EVICTION_BATCH), OUTBOUND_IMAGE_LIMIT + 1, None, 0, IMAGE_EVICTION_BATCH),
        # uploads alone breach with fewer carriers than the floor: nothing to gain
        ([1, 1], OUTBOUND_IMAGE_LIMIT + 5, None, 0, 0),
        # byte pressure from uploads: floor never shelters a 413
        ([1, 1, 1], 5, [3 * MB] * 3, 25 * MB, 3),
        # bytes bind before blocks: 2 MB frames, 13 of them
        ([1] * 13, 0, [2 * MB] * 13, 0, IMAGE_EVICTION_BATCH),
        # empty
        ([], 0, None, 0, 0),
    ],
)
def test_retire_count(blocks, reserved, sizes, reserved_bytes, expected):
    assert (
        outbound_image_retire_count(
            blocks, reserved, carrier_bytes_newest_first=sizes, reserved_bytes=reserved_bytes
        )
        == expected
    )


_UNREADABLE = "data:image/png;base64," + base64.b64encode(b"not an image header at all").decode("ascii")
_REMOTE = "https://example.com/shot.png"


def test_quantum_shrinks_to_the_fit_window_for_heavy_carriers():
    """Three-block carriers: a batch of eight is wider than the window, so the retire count
    must still be a step function (hold for window - floor turns), never ``total - floor``."""
    window = OUTBOUND_IMAGE_LIMIT // 3
    counts = [outbound_image_retire_count([3] * n, 0) for n in range(window + 1, window + 10)]
    assert all(c > 0 for c in counts)
    assert all(3 * (n - c) <= OUTBOUND_IMAGE_LIMIT for n, c in zip(range(window + 1, window + 10), counts))
    moves = sum(a != b for a, b in itertools.pairwise(counts))
    assert moves <= len(counts) // (window - OUTBOUND_IMAGE_FLOOR)


def test_unfixable_upload_breach_still_retires_in_batches():
    """#133999: when reserved uploads alone exceed the block ceiling, retiring tool images
    cannot make the request fit, so the retire count must still be a step function of the
    carrier count. Retiring to exactly ``total - floor`` would rewrite the cached prefix on
    every new tool image."""
    uploads = 51
    span = range(1, 31)
    counts = [outbound_image_retire_count([1] * n, uploads) for n in span]
    kept = [n - c for n, c in zip(span, counts)]
    assert all(k >= min(n, OUTBOUND_IMAGE_FLOOR) for n, k in zip(span, kept))
    assert all(k < OUTBOUND_IMAGE_FLOOR + IMAGE_EVICTION_BATCH for k in kept)
    moves = sum(a != b for a, b in itertools.pairwise(counts))
    assert moves <= -(-(len(span) - OUTBOUND_IMAGE_FLOOR) // IMAGE_EVICTION_BATCH)


def test_unfixable_upload_breach_under_byte_pressure_fits_and_still_steps():
    """The hold never keeps a request over the byte budget, and byte pressure narrows the
    step instead of collapsing to the floor (which would move the frontier every image)."""
    span = range(1, 31)
    counts = [
        outbound_image_retire_count(
            [1] * n, OUTBOUND_IMAGE_LIMIT + 1, carrier_bytes_newest_first=[3 * MB] * n, reserved_bytes=6 * MB
        )
        for n in span
    ]
    kept = [n - c for n, c in zip(span, counts)]
    assert all(6 * MB + 3 * MB * k <= 24 * MB for k in kept)
    assert all(k >= min(n, OUTBOUND_IMAGE_FLOOR) for n, k in zip(span, kept))
    # bytes allow 6 carriers, floor is 3 -> a 4-carrier quantum, so at most one move per 4 images
    moves = sum(a != b for a, b in itertools.pairwise(counts))
    assert moves <= -(-(len(span) - OUTBOUND_IMAGE_FLOOR) // 4)


def _mixed_tool_history(sizes: list[int], uploads: int) -> list[dict]:
    """Uploads (unreadable headers -> strict ceiling) plus one screenshot tool round per size."""
    rows: list[dict] = [
        {"role": "user", "content": [{"type": "text", "text": "look"}]
         + [{"type": "image_url", "image_url": {"url": "data:image/png;base64," + "U" * 285_000}}] * uploads}
    ]
    for i, size in enumerate(sizes):
        rows.append({"role": "assistant", "content": "shot", "tool_calls": [
            {"id": f"c{i}", "type": "function", "function": {"name": "vision_analyze", "arguments": "{}"}}]})
        rows.append({"role": "tool", "tool_call_id": f"c{i}", "content": [
            {"type": "text", "text": f"shot {i}"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64," + "Q" * size}}]})
    return rows

