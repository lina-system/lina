"""The bash a file node runs (``file_node.py``): the facts script the hub sends over ssh.

The node offers bash, coreutils and ``/proc``, but no ``getconf`` or recent Python, and its login shell is not bash:
the script is run as ``bash -c <script> lina-file-node``.
"""

from __future__ import annotations

FACTS = r"""printf 'free_kb=%s\n' "$(df -Pk "$HOME" 2>/dev/null | tail -n 1 | tr -s ' ' | cut -d' ' -f4)"
printf 'cores=%s\n' "$(grep -c '^processor' /proc/cpuinfo 2>/dev/null)"
printf 'load=%s\n' "$(cut -d' ' -f1 /proc/loadavg 2>/dev/null)"
printf 'bash=%s\n' "$BASH_VERSION"
"""
