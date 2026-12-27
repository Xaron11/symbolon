#!/usr/bin/env bash
# Deletes the Rust build caches of main that a newer one replaced: same job, older lockfile.
# The Nix caches are pruned where they are saved (cache-nix-action).
# Usage: prune-caches.sh [--dry-run]
set -euo pipefail

# A key ends in the hash of what it was built from; everything before it names the job.
gh cache list --ref refs/heads/main --limit 100 --json id,key,createdAt --jq '
    map(select(.key | test("^(v0-rust|agent-target)-")))
    | group_by(.key | sub("-[^-]+$"; ""))[]
    | sort_by(.createdAt)[:-1][]
    | "\(.id) \(.key)"' |
    while read -r id key; do
        echo "superseded: $key"
        [[ "${1:-}" == --dry-run ]] || gh cache delete "$id"
    done
