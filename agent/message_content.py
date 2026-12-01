from __future__ import annotations

from collections.abc import Mapping
from typing import Any


_NON_TEXT_PART_TYPES = {"image", "image_url", "input_image", "audio", "input_audio"}
_TEXT_KEYS = ("text", "content", "input_text", "output_text", "summary_text")


def _field(value: Any, key: str) -> Any:
    return value.get(key) if isinstance(value, Mapping) else getattr(value, key, None)


def _text_from_part(part: Any) -> str:
    if part is None:
        return ""
    if isinstance(part, str):
        return part
    if str(_field(part, "type") or "").strip().lower() in _NON_TEXT_PART_TYPES:
        return ""
    for key in _TEXT_KEYS:
        text = _field(part, key)
        if isinstance(text, str):
            return text
    return ""


def flatten_message_text(content: Any, *, sep: str = "\n") -> str:
    """Return the visible text from common chat/Responses message content shapes."""
    if content is None:
        return ""
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return sep.join(chunk for chunk in map(_text_from_part, content) if chunk)
    text = _text_from_part(content)
    if text:
        return text
    try:
        return str(content)
    except Exception:
        return ""


_LOG_TEXT_PART_TYPES = {"text", "input_text", "output_text"}
_LOG_IMAGE_PART_TYPES = {"image_url", "input_image"}


def _summarize_user_message_for_log(content: Any, *, sep: str = " ") -> str:
    """Flatten message content to plain text: text parts joined with ``sep`` (``" "`` for logs; ``"\\n"`` for memory
    providers feeding regexes), images → ``[N image(s)]`` marker, ``""`` for None, ``str(content)`` for other scalars."""
    if not isinstance(content, list):
        try:
            return "" if content is None else str(content)
        except Exception:  # health: allow BLE001 -- a log/memory summary must never raise on an odd content object
            return ""
    text_bits: list[str] = []
    image_count = 0
    for part in content:
        if isinstance(part, str) and part:
            text_bits.append(part)
        elif isinstance(part, dict):
            ptype = str(part.get("type") or "").strip().lower()
            text = part.get("text")
            if ptype in _LOG_TEXT_PART_TYPES and isinstance(text, str) and text:
                text_bits.append(text)
            elif ptype in _LOG_IMAGE_PART_TYPES:
                image_count += 1
    note = f"[{image_count} image{'s' if image_count != 1 else ''}]" if image_count else ""
    return " ".join(bit for bit in (note, sep.join(text_bits).strip()) if bit)
