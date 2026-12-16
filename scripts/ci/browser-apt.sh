#!/usr/bin/env bash
ms_list=/etc/apt/sources.list.d/microsoft-prod.list
if [[ -f "$ms_list" ]]; then
  [[ ! -e "$ms_list.disabled" && ! -L "$ms_list.disabled" ]] || exit 1
  sudo mv "$ms_list" "$ms_list.disabled"
  trap 'sudo mv "$ms_list.disabled" "$ms_list"' EXIT
fi
