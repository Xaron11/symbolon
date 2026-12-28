# Desktop app

The desktop app does everything the CLI does, with screens for locations, scans, comparisons and plans. It uses the same catalog as the CLI, so locations added in one appear in the other.

## Installing

Downloads are on the [releases page](https://github.com/Xaron11/symbolon/releases), next to `SHA256SUMS` (check them with `sha256sum -c SHA256SUMS`):

| System         | File                                      | How                                                                                                                               |
| -------------- | ----------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------- |
| Any Linux      | `symbolon-app-<version>-x86_64.AppImage`  | `chmod +x` it and run it. It needs no installation.                                                                               |
| Debian, Ubuntu | `symbolon-app-<version>-x86_64.deb`       | `sudo apt install ./symbolon-app-<version>-x86_64.deb`; Symbolon appears in the applications menu.                                |
| Windows        | `symbolon-app-<version>-x86_64-setup.exe` | Run it; it installs for your user only. Windows may warn that the publisher is unknown, because the installer is not code-signed. |
| NixOS, Nix     | flake package `symbolon-app`              | `nix run github:Xaron11/symbolon#symbolon-app`, or add `packages.<system>.symbolon-app` to your system.                           |

Every package includes the Android agent, so phones are scanned at full speed ([Concepts](concepts.md)).

The decisions behind these formats are in [ADR-0026](adr/0026-desktop-app-distribution.md).

## The catalog

The app opens the same catalog as the CLI: `SYMBOLON_CATALOG` if it is set, otherwise the default path listed in [Command-line usage](cli.md#the-catalog).

## Changing backups

A **plan** lists what would make one or more backups match a source. Nothing is written to a location until you apply it, and what is replaced or removed is kept.

1. **Make it.** Compare the locations, then choose **Make a plan…** and say which one to copy from. The plan can cover all differences, only the rows you ticked, or only what the filters show. Backups have to be folders on this computer; phones and imported locations cannot be backups yet.
2. **Review it.** Each backup has a card with what would be copied, replaced, moved and removed, and how much space is free. Only ticked changes are applied. Files that only the backup has start unticked, and so do those that need a look, such as a file that is newer in the backup than in the source. A plan waits in **Plans**, so you can review it today and apply it when the drive is plugged in.
3. **Apply it.** The dialog lists the numbers once more, and asks you to confirm the folder of a backup that is written to for the first time. All backups with changes left must be connected. Files that changed since the plan was made are left alone; **Show what was left alone** lists them with the reason.
4. **Undo it** if you change your mind. Old versions, moved and removed files return to their places, and copied files go to quarantine. Files changed since then are left alone.

After **Cancel**, closing the app, a crash or a pulled cable, open the plan again to continue or undo it. The app reminds you of unfinished plans when it starts.

The **Quarantine** tab of a location holds what plans replaced or removed there. **Restore** puts the files of a run back and never replaces one that is there now. **Delete…** and **Empty quarantine…** delete files for good; nothing else in the app does.

What exactly counts as a change, and the same steps in a terminal: [Update a backup](cli.md#update-a-backup).

## Troubleshooting

- **The window stays blank or white (Linux, often with NVIDIA graphics):** start it with `WEBKIT_DISABLE_DMABUF_RENDERER=1`, for example `WEBKIT_DISABLE_DMABUF_RENDERER=1 ./symbolon-app-<version>-x86_64.AppImage`.
- **An AppImage does not start on NixOS:** use the Nix package, or `appimage-run` from nixpkgs.
