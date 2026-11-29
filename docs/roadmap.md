# Roadmap

Symbolon is for people with many devices and drives who want to always know what they have and not lose files by accident: data hoarders, backups, home labs. It stays a power-user tool that is simple to install. Symbolon is currently a pre-release: versions are `0.x`, and the catalog, exports and interfaces can still change between them.

Where it is going:

- **Safe writes:** copy, move and quarantine files through reviewed plans, first on local drives, then on phones.
- **Integrity checks:** find files whose content changed silently, against what the catalog recorded.
- **More sources:** SSH first, then SMB, SFTP, WebDAV (Nextcloud), Immich and MTP.
- **More clients:** a TUI, a web UI served from your own machine, and an Android companion app.
- **A library:** `symbolon-core` on crates.io, for building other applications.
- **Platforms:** Linux and Windows, with Android as a device to scan.

The reasoning and the milestone list are in [ADR-0027](adr/0027-project-direction.md). Acceptance criteria and open issues for each milestone are on the [milestones page](https://github.com/Xaron11/symbolon/milestones).
