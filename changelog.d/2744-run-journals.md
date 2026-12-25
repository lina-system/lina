### Changed

- A node keeps the journals of its runs in `journals/` in its own folder, where no run may write, and no longer in the tasks' folders. What it reports, resumes and saves of a run comes from there only. The first start of the new version moves the journals that are there (lina#2744)
- An older node put back on the same folder does not find the moved journals. Before you start it, stop the node, copy each `journals/<task>/<run>.jsonl` to `tasks/<task>/<run>/session.jsonl` as a new plain file of the node's user, and remove `journals/moved`, so that the next upgrade moves the journals again. Without the copies, usage that was not reported yet is missing, a run that waits at its saved revision ends, and a run without a saved revision starts a new session. With `journals/moved` left there, a later upgrade ends the runs that the older node saved (lina#2744)
- Run journals count toward a node's `--disk` limit and go together with the folder of their task (lina#2744)
