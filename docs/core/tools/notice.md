# `notice`

`notice` takes `line`, one sentence for the person, and writes it as a notice of the turn's agent, kind `word`, about
the session's goal ([notices.md](../notices.md)). Only a goal's session is offered it ([goal.md](../goal.md#the-tools));
an app conversation's reply is already the agent's word to the person. It is for a line the person should know and need
not act on; a decision that is theirs is a to-do (`todo_open`), and an agent's tier-2 decision `plan` records is told by
itself. It writes no to-do, no card and no message, and sends no
frame. The result is `{"notice_id": "<uuid>"}`.

An empty `line` is refused with `a notice needs a line: one sentence for the person`, and a line that is not one line
and one sentence with `a notice is one line and one sentence`. The core does not check its language.
