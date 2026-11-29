# 0006. Feature gates in `symbolon-core`

- **Status:** Accepted
- **Date:** 2026-11-24
- **Updated:** 2026-11-29: library users as consumers, Windows volume serials in M8, one feature per remote source

## Context

Other applications built on `symbolon-core` as a library ([ADR-0027](0027-project-direction.md)), a mobile app ([ADR-0021](0021-gui-clients.md)) and the on-device agent should reuse the pure logic without pulling in desktop-only parts. Open question §15.4.

## Decision

Always compiled (pure, portable): `hash`, `pathkey`, `catalog` (with `rusqlite` bundled), `compare`, `plan`, `Query`, the `Scanner` event types and the `Source` trait.

Cargo features:

| Feature               | Default | Contents                                                                                               |
| --------------------- | ------- | ------------------------------------------------------------------------------------------------------ |
| `local`               | yes     | `LocalSource`, walker, local hash pipeline (`rayon`, `ignore`-style patterns).                         |
| `android-adb`         | yes     | `transport::android`: `AndroidTransport`, `SystemAdb` (spawns `adb`), `AdbSource`.                     |
| `identity`            | yes     | Per-OS volume/device fingerprinting (Linux `/dev/disk/by-uuid`, statfs; Windows volume serials in M8). |
| `exec`                | no      | Plan executor with journal and verification (M7).                                                      |
| `report-html`         | no      | HTML report renderer (M8).                                                                             |
| one per remote source | no      | SSH, SMB, SFTP, WebDAV, Immich, MTP sources as they arrive (M12), each with its own dependencies.      |

The agent builds core with `default-features = false, features = ["local"]`. A library user or mobile consumer picks the features it needs, or brings its own `Source`/transport. Platform-specific code inside a feature sits behind `cfg(target_os)` modules, never at the API surface.

## Consequences

- CI should build core with `--no-default-features` and with each feature alone, to catch accidental coupling (add when the features exist, M1+).
- Tests for the ADB layer use a mock `AndroidTransport` and do not need the `android-adb` feature's process spawning.
