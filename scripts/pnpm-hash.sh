#!/usr/bin/env bash
# Updates pnpmDeps.hash in flake.nix to match pnpm-lock.yaml.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"
pattern='hash = "sha256-[A-Za-z0-9+/]*=*";'
[[ "$(grep -c "$pattern" flake.nix)" == 1 ]] || {
    echo "error: expected exactly one sha256 hash in flake.nix" >&2
    exit 1
}
old="$(grep -o "$pattern" flake.nix | cut -d'"' -f2)"
set_hash() { sed -i "s|$pattern|hash = \"$1\";|" flake.nix; }

# Nix reuses the store path of a hash it already has without looking at the lockfile, so only an
# unknown hash makes it fetch and report the real one.
trap 'set_hash "$old"' EXIT
set_hash "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
log="$(nix build --no-link .#symbolon-app.pnpmDeps 2>&1)" || true
new="$(sed -n 's/^ *got: *\(sha256-[A-Za-z0-9+/]*=*\)$/\1/p' <<<"$log")"
[[ -n "$new" ]] || {
    printf '%s\n' "$log" >&2
    echo "error: nix did not report a hash" >&2
    exit 1
}
trap - EXIT
set_hash "$new"
if [[ "$new" == "$old" ]]; then
    echo "pnpmDeps hash is up to date"
else
    echo "pnpmDeps hash: $old -> $new"
fi
