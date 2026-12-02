# `checklist`

`checklist` keeps one task list per conversation. A call without `items` reads it. `items` replaces the whole list,
or with `merge` true updates the items with those ids in the fields given and appends the new ones. A status the tool
does not know becomes `pending`, and an item with empty content refuses the whole write. The list holds at most 100
items, and content over 500 characters is cut. Every call returns the full list and a count by status.

The list is stored only as the tool's results in the transcript. The first call of a turn reads the newest one back,
so the list survives a restart of the core.
