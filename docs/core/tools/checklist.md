# `checklist`

`checklist` keeps the task list of one turn. A call without `items` reads it. `items` replaces the whole list,
or with `merge` true updates the items with those ids in the fields given and appends the new ones. A status the tool
does not know becomes `pending`, and an item with empty content refuses the whole write. The list holds at most 100
items, and content over 500 characters is cut. Every call returns the full list and a count by status.

The list lives in memory for the turn and starts empty. Nothing rebuilds it from earlier results, so the next turn
and a restart of the core both start from none. Each call's result stays in the transcript. Work that will not
finish in this turn is a goal, opened with `goal_open`.
