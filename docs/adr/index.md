# Decision records

An architecture decision record (ADR) captures one significant decision: the context, what was decided, and the consequences. ADRs are how this project deviates from or refines the [specification](../start.md) without losing track of why.

| ADR                                                     | Decision                                                                           |
| ------------------------------------------------------- | ---------------------------------------------------------------------------------- |
| [0001](0001-stack-and-layout.md)                        | Workspace layout, toolchain pin, frontend stack                                    |
| [0002](0002-nix-and-cross-compilation.md)               | Nix flake, rust-overlay, crane, zig cross-compilation for Android                  |
| [0003](0003-android-agent-musl.md)                      | Static musl agent on Android; `sha256sum` fallback rules; device evidence          |
| [0004](0004-raw-path-encoding.md)                       | Raw path bytes, WTF-8 on Windows, path keys                                        |
| [0005](0005-export-format-and-import-conflicts.md)      | `.symbolon` file identity and import conflict policy                               |
| [0006](0006-core-feature-gates.md)                      | Cargo features in `symbolon-core`                                                  |
| [0007](0007-development-workflow.md)                    | Branches, hooks, CI, releases, project management                                  |
| [0008](0008-documentation-and-editor-tooling.md)        | rustdoc and TSDoc rules, mdBook site, link checks, language servers                |
| [0009](0009-core-scan-design.md)                        | Catalog access, schema v1 choices, hashing and the scan pipeline                   |
| [0010](0010-comparison-engine.md)                       | Comparison categories, move matching, hashing on demand, paged results             |
| [0011](0011-cli-conventions.md)                         | Catalog location, output formats, exit codes, Ctrl-C                               |
| [0012](0012-scan-lock.md)                               | One scan per location, enforced with an OS file lock                               |
| [0013](0013-imported-locations.md)                      | Imported locations, export contents, replacing data on import                      |
| [0014](0014-imports-and-local-locations.md)             | Imports never replace a scanned local location without a choice                    |
| [0015](0015-opening-files-beneath-the-root.md)          | Files are opened component by component without following links                    |
| [0016](0016-device-fingerprints.md)                     | Filesystem fingerprints, finding moved locations, confirmation rules               |
| [0017](0017-android-over-adb.md)                        | Android transport, agent protocol, hashing on the phone, fallback, phone locations |
| [0018](0018-phone-hashing-threads.md)                   | Four hashing threads on phones                                                     |
| [0019](0019-directories-and-symlinks-in-comparisons.md) | Link targets, and directories and symlinks in comparisons                          |
| [0020](0020-mit-or-apache-license.md)                   | MIT OR Apache-2.0 instead of GPL-3.0-or-later                                      |
| [0021](0021-gui-clients.md)                             | One Svelte codebase for every GUI client                                           |
| [0022](0022-design-system.md)                           | Design system: tokens, components and keyboard                                     |
| [0023](0023-offset-reads.md)                            | Offset reads, sort orders and a tree for results                                   |
| [0024](0024-app-core-bridge.md)                         | The app–core bridge                                                                |
| [0025](0025-agent-inspection-bridge.md)                 | A debug-only bridge for agents to see the app                                      |
| [0026](0026-desktop-app-distribution.md)                | Shipping the desktop app                                                           |
| [0027](0027-project-direction.md)                       | Project direction: audience, 0.x releases, sources and clients after M8            |
| [0028](0028-safe-writes.md)                             | Safe writes: plans, location IDs, verified copies, quarantine, journal             |
| [0029](0029-saved-comparisons.md)                       | Saved comparisons: stored in the catalog, shapes, removal                          |

## Writing a new ADR

1. Copy [`0000-template.md`](0000-template.md) to the next free number with a short slug.
2. Fill in context, decision and consequences. Be specific enough that someone can check the code against it.
3. Add it to the table above and to `docs/SUMMARY.md`, and open it in the same PR as the change it describes.
4. To reverse a decision, write a new ADR and mark the old one `Superseded by NNNN`. The old decision stays as it was written.

## Keeping ADRs current

An ADR describes a decision that still holds, so it is kept up to date: when its scope, status, follow-ups or facts change (a planned item is scheduled, a gap is closed, a number is measured again), edit it in place and add or update an `Updated: YYYY-MM-DD` line under the date with a few words on what changed. Git keeps the earlier wording. Reversing the decision itself still needs a new ADR (step 4).
