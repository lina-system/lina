### Changed

- A node keeps the journals of its runs in `journals/` in its own folder, where no run may write, and no longer in the tasks' folders. What it reports, resumes and saves of a run comes from there only. The first start of the new version moves the journals that are there (lina#2744)
- After a step back to an older node on the same folder, usage that was not reported yet is missing and a run without a saved revision cannot go on. A run with a saved revision goes on only on another node of that version, or where the task's folder is gone (lina#2744)
- Run journals count toward a node's `--disk` limit and go together with the folder of their task (lina#2744)
