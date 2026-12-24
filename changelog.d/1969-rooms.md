### Fixed

- Stop reading a messenger room or a calendar as soon as you leave it out, also while its messages are queued or its pages are being read. Mail is checked by its thread and addresses before its text is fetched, and scheduled mail counts fetch no text (lina#1969)
- LINA Helper no longer reads left-out KakaoTalk and Messages rooms on the Mac or sends them to the core. If the core cannot say which rooms are left out, it reads and sends nothing more until the next pass (lina#1969)
