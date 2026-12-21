#!/bin/sh
# Per-user bootstrap. A truncated pipe must never start a partial installer.
{
    set -eu
    tmp=$(mktemp -d)
    trap 'rm -rf -- "$tmp"' EXIT
    curl -fsSL --proto '=https' --proto-redir '=https' \
        https://raw.githubusercontent.com/Proteus-harness/Proteus-desktop/main/scripts/install.py \
        -o "$tmp/install.py"
    python3 "$tmp/install.py" "$@"
}
