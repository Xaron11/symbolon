# 0027. Project direction after M8

- **Status:** Accepted
- **Date:** 2026-11-29

## Context

The specification was written for a first version: its non-goals (§2) rule out network sources and an Android app, and its milestones (§13) end with M8. M0–M6 are released (v0.8.0): the read-only workflow works in the CLI, the desktop app and over ADB. What comes after M8 needs a direction: who Symbolon is for, how releases are numbered, which devices and clients it grows into, and what the core library promises to others.

## Decision

1. **Audience.** People with many devices and drives who want to always know what they have and not lose files by accident: data hoarders, backups, home labs. Symbolon is a power-user tool that stays simple to install and free of bloat.

2. **Releases are 0.x pre-releases for now.** No 1.0 is planned yet. What may change between minor versions (the core API, the catalog, exports, CLI output) is settled by its own ADR ([#192](https://github.com/Xaron11/symbolon/issues/192)).

3. **Three products from one workspace:** the CLI, the desktop app, and `symbolon-core` as a library for other applications. The core's public API is designed for outside users, documented, checked for semver breaks in CI and published to crates.io (M9).

4. **Platforms.** Linux and Windows are first-class; Windows reaches that in M8. Android is supported as a scanned device. macOS stays possible (no Unix-only assumptions outside platform modules) but is not planned.

5. **More sources** beyond local mounts and ADB: SSH, SMB, SFTP, WebDAV (Nextcloud), Immich, MTP. Each one gets its own ADR that starts from where hashing happens:
   - on the device, with a pushed agent as on Android ([ADR-0003](0003-android-agent-musl.md), [ADR-0017](0017-android-over-adb.md)): only the index crosses the network;
   - over the wire: every byte is read by the host;
   - from hashes the server already keeps (Immich, some Nextcloud setups): only usable when the algorithm matches, since spec §5.3 forbids comparing different algorithms.

   SSH with the agent comes first. Cloud object storage (S3, R2 and similar) stays out of scope.

6. **More clients:** a TUI, the web UI served by a local Rust process, and an Android companion app, all from the same core and, for graphical clients, the same Svelte codebase ([ADR-0021](0021-gui-clients.md)).

7. **Still out of scope:** bidirectional sync. Writes stay explicit, reviewed plans (spec §8).

8. **Milestones after M6**, each ending with a minor release:

   | Milestone                   | Release  | Contents                                                               |
   | --------------------------- | -------- | ---------------------------------------------------------------------- |
   | M7 Safe write operations    | v0.9.0   | Local writes only                                                      |
   | M8 Reports and polish       | v0.10.0  | HTML report, full Windows support, signed installer, roadmap           |
   | M9 Library and distribution | v0.11.0  | Core as a library, compatibility policy, crates.io, package channels   |
   | M10 Android writes          | v0.12.0  | M7's plans executed on phones over ADB                                 |
   | M11 Integrity checks        | v0.13.0  | Find silent corruption against the catalog; byte-for-byte verification |
   | M12 Remote sources          | v0.14.0+ | The sources in decision 5, SSH first                                   |
   | M13 More clients            | later    | TUI, web UI, Android companion                                         |

   The [milestones on GitHub](https://github.com/Xaron11/symbolon/milestones) hold the acceptance criteria and issues.

## Consequences

- Spec §2, §3 and §13 are revised to match and link here. Byte-for-byte verification moves from a non-goal to M11; network sources and an Android app move from non-goals to M12 and M13.
- The core's public API becomes a promise to people outside the project: accidental breaks are caught in CI, and new sources arrive as Cargo features ([ADR-0006](0006-core-feature-gates.md)) so library users only build what they use.
- Network sources bring credentials, which the catalog has never held. Their ADRs must settle where secrets live (for example `ssh-agent` or the system keyring, never the catalog or exports) before any of them ships.
- Revisit if a 1.0 becomes a goal, or if a source or client turns out to need more than the shared core can offer.
