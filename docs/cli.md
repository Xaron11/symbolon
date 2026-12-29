# Command-line usage

`symbolon` compares directories, disks and pendrives from the shell, and brings backups up to date. This chapter walks through a typical session, then covers output formats, exit codes and scripting. Every command has `--help`, and `man symbolon` works where the man pages are installed. The conventions here are decided in [ADR-0011](adr/0011-cli-conventions.md).

## Installing

- **Release archives** (Linux x86-64, Windows x86-64) on the [releases page](https://github.com/Xaron11/symbolon/releases) contain the binary, man pages (`man/`), completion scripts (`completions/`), and the Android agent `symbolon-agent-aarch64-linux-musl`, which Symbolon pushes to phones to scan them.
- **Nix:** `nix run github:Xaron11/symbolon -- --help`, or add the flake's `packages.<system>.symbolon` to your system. The package installs man pages and bash, zsh and fish completions. It includes the Android agent.
- **Desktop app:** packages for Linux and Windows and a Nix package are described in [Desktop app](desktop-app.md).
- **From source:** `cargo build --release -p symbolon-cli` in the dev shell; the binary is `target/release/symbolon`. `just build-agent` builds the agent (`target/aarch64-unknown-linux-musl/release-agent/symbolon-agent`); set `SYMBOLON_AGENT` to its path.

Shell completions for other setups: `symbolon completions bash|zsh|fish|elvish|powershell` prints the script, for example `symbolon completions zsh > ~/.zfunc/_symbolon`.

## The catalog

Everything `symbolon` learns goes into one SQLite database, the catalog: saved locations, their files, sizes, modification times and hashes. By default it lives at:

| Platform | Path                                                |
| -------- | --------------------------------------------------- |
| Linux    | `~/.local/share/symbolon/catalog.db`                |
| Windows  | `%LOCALAPPDATA%\symbolon\catalog.db`                |
| macOS    | `~/Library/Application Support/symbolon/catalog.db` |

`--catalog <PATH>` or the `SYMBOLON_CATALOG` environment variable selects another one. The catalog contains full paths and hashes of your files, so treat it, and the export files below, as private data. On Linux and macOS Symbolon creates them readable only by you (mode `0600`, and `0700` for directories it creates). Files and directories that already exist keep their permissions.

## A session

Suppose a laptop folder is backed up to a USB disk, and you want to know whether the backup is current.

### Save the locations

A location is a directory with a label. Every other command refers to it by label.

```console
$ symbolon location add laptop ~/Documents
LABEL   ROOT                POLICY  ALGO    FILES  SIZE  HASHED  LAST SCAN  DEVICE
laptop  /home/me/Documents  lazy    blake3  0      0 B   0       never      fs:9ee6adca-89bf-4eaf-9e85-4f0a008d8b53:/me/Documents
$ symbolon location add backup /mnt/usb/Documents --policy eager
```

The **hash policy** decides when file contents are read. `eager` hashes every file during a scan; `lazy` (the default) only records names, sizes and times, and hashes later, only the files a comparison cannot decide otherwise. Lazy is much faster for large locations; eager makes later comparisons instant. `--algo` picks the hash (`blake3` by default); only locations with the same algorithm can be compared. `--ignore <pattern>` never records paths that match a pattern in `.gitignore` syntax; to leave files out of one comparison only, use the [option of `diff`](#compare).

On Linux, Symbolon also records which **device** a location is on: the filesystem's UUID and the path inside it (`DEVICE`). This lets it recognize a pendrive mounted somewhere else next time, and keeps it from scanning an empty mount point or another device as the location ([ADR-0016](adr/0016-device-fingerprints.md)). Filesystems without a UUID, such as tmpfs and network shares, have no device ID; for those the root path is trusted as before.

`symbolon location set <label>` changes a saved location:

- `--label <new>` renames it.
- `--root <path>` points it at another directory, for example where its device is mounted now, and records the device found there.
- `--policy lazy|eager` changes when files are hashed from the next scan on.

### Scan

```console
$ symbolon scan laptop backup
LABEL   STATUS     FILES  SIZE  HASHED    REUSED  WARNINGS  TIME
laptop  completed  5      65 B  0 (0 B)   0       0         0.0 s
backup  completed  5      60 B  5 (60 B)  0       0         0.0 s
```

A progress line shows on the terminal while it runs. Rescans are incremental: files whose size and modification time did not change keep their hashes (`REUSED`) and are not read again. Ctrl-C stops a scan cleanly and keeps what was recorded. Files that cannot be read (permissions, files vanishing mid-scan) are counted as warnings; `--verbose` lists them. `scan --all` scans every saved location, and `--full` hashes everything even in lazy locations.

`symbolon location list` shows every location with its last scan.

Before reading a location, `scan` checks that its device is where it was recorded:

- **Moved device.** When the device is mounted somewhere else now, for example a pendrive plugged into another port or computer, `scan` follows it to the new place and says so: `photos: its device is now at /run/media/me/USB (was /media/usb); following it`. `diff` does the same.
- **Several matches.** When the device matches several mounted directories, `scan` asks which one to use. Without a terminal it stops with exit code 4 and lists them; pick one with `symbolon location set photos --root <path>`.
- **Another device at the root.** When another device, or an empty mount point, is at the location's root and its own device is not plugged in, scanning would record every file as gone. `scan` asks first. Without a terminal it stops with exit code 4, unless you pass `--yes` to scan what is there as the location.
- **A missing location ID.** Applying a plan leaves an ID in `.symbolon/location.json` in the backup's root. A location without a device ID is recognized by it. If it is missing or different, `scan` asks and stops in the same way as for another device.
- **An empty root.** A network share or drive without a device ID leaves an empty folder when it is not mounted. If files were recorded there, `scan` asks before recording them as gone. Without a terminal it stops with exit code 4, unless you pass `--yes`; `scan --all` skips the location.
- **`scan --all`.** It skips locations whose device is not connected and scans the rest.

### Compare

```console
$ symbolon diff laptop backup
CATEGORY   ROWS  ENTRIES  SIZE
identical  1     2        26 B
different  1     2        18 B
only_in    2     2        21 B
moved      1     2        24 B
renamed    1     2        36 B

CATEGORY   PATH            laptop                   backup
only_in    2019.txt        -                        8 B
different  draft.txt       9 B                      9 B
only_in    notes-copy.txt  13 B                     -
moved      old/beach.jpg   photos/beach.jpg (12 B)  12 B
renamed    todo-list.txt   todo.txt (18 B)          18 B
```

The first table sums up every category: rows, entries (files, folders and symlinks) and the size of their files. The second lists each difference with one column per location: the file's size, `dir` for a folder, `-> <target>` for a symlink (`-> ?` while its target is unknown), its path there when it differs (moves, renames, case variants), or `-` where it is missing. Folders end in `/`. Identical rows are left out of the list; `--all` shows them too.

| Category     | Meaning                                                                                                                      |
| ------------ | ---------------------------------------------------------------------------------------------------------------------------- |
| `identical`  | Same path, same content (files) or target (symlinks) everywhere.                                                             |
| `different`  | Same path, different size, content or target, or a file in one location and a folder or symlink in another.                  |
| `only_in`    | Present in some locations only. A folder is listed only when nothing compared lies inside it there, such as an empty folder. |
| `moved`      | Same content and file name in another folder.                                                                                |
| `renamed`    | Same content under another name.                                                                                             |
| `collision`  | Several entries of one location map to one path (case or Unicode spelling).                                                  |
| `unverified` | Same path and size, not hashed, so equality is unknown; for symlinks, a target not read yet.                                 |

[Concepts](concepts.md) explains how these are decided. Before listing, `diff` hashes what it needs in lazy locations, with progress; `--no-hash` skips that and leaves such files `unverified`. A location that is not connected is reported, and its files stay unverified.

Useful options:

- `laptop:Photos` compares a folder of a location; any number of locations can be compared at once.
- `--only different,only-in`, `--kind file,dir,symlink`, `--ext jpg`, `--min-size`, `--max-size` and `--under <folder>` narrow the list; the summary always covers everything. `--summary` prints only the totals. Size and extension filters match files only.
- `--case-insensitive` and `--nfc` match paths regardless of letter case or Unicode spelling, for example between Linux and Windows or macOS disks.
- `--ignore <pattern>` leaves out what a pattern in `.gitignore` syntax matches, such as `node_modules/` or `*.tmp`, on every side; it can be repeated. Patterns are matched from the compared folders, and `--case-insensitive` and `--nfc` apply to them too. `!pattern` brings back what an earlier pattern left out, but nothing inside a folder that is left out. Nothing changes in the catalog, unlike with the patterns of `location add`, which keep files from being recorded at all.
- `--fast 2s` treats files of equal size whose times differ by at most 2 seconds as equal without reading them, marked `(assumed)`: fast, but not proof.

### Update a backup

A **plan** lists what would make one or more backups match a source. You review it, and nothing is written before you say so.

```console
$ symbolon plan create laptop backup
PLAN  STATUS  CREATED               SOURCE  BACKUPS  CHANGES  TICKED  TO COPY  PROBLEMS
1     draft   2026-12-27T18:30:00Z  laptop  backup   5        4       22 B     0
nothing is written yet: review it with `symbolon plan show 1`, then `symbolon plan apply 1 --apply`
$ symbolon plan show 1
BACKUP  CHANGE   ALL  SIZE  TICKED  SIZE
backup  move     2    30 B  2       30 B
backup  replace  1    9 B   1       9 B
backup  copy     1    13 B  1       13 B
backup  remove   1    8 B   0       0 B

backup: 22 B to copy; 412.6 GiB free

TICKED  CHANGE   BACKUP  PATH                               SIZE  STATUS  NOTE
yes     move     backup  old/beach.jpg -> photos/beach.jpg  12 B
yes     move     backup  todo-list.txt -> todo.txt          18 B
yes     replace  backup  draft.txt                          9 B
yes     copy     backup  notes-copy.txt                     13 B
no      remove   backup  2019.txt                           8 B
```

Only ticked changes are applied. Files that only the backup has start unticked, and so do backup files that are newer than the source's or that were edited in the backup. Change that with `plan tick` and `plan untick`:

```sh
symbolon plan tick 1 --only remove          # also remove what only the backup has
symbolon plan untick 1 --under photos/raw   # leave this folder of the backup alone
```

`--only` takes `copy`, `replace`, `move`, `remove`, `mkdir` and `problem`, and `--under` a path in the backup, which includes files that would move out of it; `plan show` accepts both too. A `problem` is a difference that a plan cannot settle, such as a file where the backup has a folder; it is listed and never applied.

`plan apply 1` shows what would happen, and `plan apply 1 --apply` does it:

```console
$ symbolon plan apply 1 --apply
  backup at /mnt/usb/Documents: move 2 files (30 B), replace 1 file (9 B), copy 1 file (13 B)
Apply plan 1? [y/N] y
PLAN  STATUS   DONE  SKIPPED  FAILED  COPIED
1     applied  4     0        0       22 B
```

- **Nothing is deleted or overwritten.** Removed files and old versions move to the backup's quarantine, `.symbolon/quarantine/`. They use space there until you empty it.
- **Every copy is checked.** It is read back and compared before it gets its name.
- **Files that changed since the plan was made are left alone** and listed; the exit code is then 1. Scan again and make a new plan for them.
- **It can be interrupted.** After Ctrl-C, a crash or a pulled cable, run the same command again to continue, or `plan undo` to go back.
- **An unknown folder needs your word.** A backup without a device ID, such as a network share, is confirmed once. It then gets an ID file, `.symbolon/location.json`, by which it is recognized.

`plan undo 1` returns old versions, moved and removed files to their places, moves what the plan had copied to quarantine, and removes the folders it created if they are empty. Files that changed since then are left alone.

Options of `plan create`:

- Several backups can be given: `plan create laptop usb nas:Documents`. Each is brought in line with the first location. All that still have changes left must be connected when the plan is applied.
- `--permissions` copies file permissions as well. Where a backup cannot store them, such as a FAT pendrive or on Windows, files are copied without them and counted. Without the option, copies get the usual permissions for new files, so other users of the computer may be able to read a copy of a private file.
- `--case-insensitive` and `--nfc` match paths as in `diff`.
- `--ignore <pattern>` leaves files out as in `diff`: they are neither copied nor listed for removal.

What a location ignores by its own patterns is not planned either: a backup is not given files that it ignores, and its files are not listed for removal if the source ignores them.

`plan list` shows every plan, and `plan discard 1` drops one that was not applied. Phones and imported locations cannot be backups. Folders that only the backup has are not removed, so `diff` may still list empty ones, for example after their files moved.

If a plan stopped halfway and cannot be finished, for example because a drive is lost, `plan close 1` gives up on the rest. What was done stays, and `plan undo 1` can still take it back on the drives that are there.

To make the same plan again and again, or on a schedule, [save the comparison](#save-a-comparison).

### The quarantine

```console
$ symbolon quarantine list backup
RUN                       FILES  SIZE
20261227-183000-7feafb50  1      9 B
$ symbolon quarantine restore backup 20261227-183000-7feafb50
$ symbolon quarantine empty backup
Delete 1 file (9 B) from the quarantine at /mnt/usb/Documents for good? This cannot be undone. [y/N]
```

`restore` moves the files of a run back to where they were, and leaves those whose place is taken. It works without the catalog that made the plan. `empty` is the only command that deletes files, and it keeps runs of a plan that is not finished. Name runs to delete only those.

### Save a comparison

A comparison that you make again and again can be saved, with what each location is for and its settings:

```console
$ symbolon job add images --source disk1 --backup disk2 --backup disk3 --ignore '*.tmp'
NAME    SOURCE  BACKUPS       ONLY COMPARED  LAST RUN  TO REVIEW
images  disk1   disk2, disk3  -              never     -
$ symbolon job add phone --compare phone --compare nas:Phone
```

A saved comparison has either one `--source` with its `--backup`s, or only locations to `--compare`. Compared locations can be added to the first kind as well. No location has to be connected or scanned for this. Several sources are not supported yet.

- `--new`, `--changed` and `--extra` say how plans list files that a backup does not have, files with other content, and files that only a backup has: `ticked`, `unticked` or `omit`. New and changed files start out ticked, extra ones unticked.
- `--permissions`, `--case-insensitive`, `--nfc`, `--fast` and `--ignore` work as in `plan create` and `diff`.

`job list` shows all of them and `job show images` one with its settings. `job edit images --extra omit` changes only what is given. A side given there replaces all sides, `--ignore` replaces all patterns, `--no-ignore` removes them, and `--permissions=false` or `--fast off` turns a setting off. `job remove images` forgets the saved comparison but no files or applied plans.

### Run a saved comparison

`job run` scans the locations, compares them and leaves a plan to review. It changes no files. The `plan` commands take the name instead of a number:

```console
$ symbolon job run images
NAME    OUTCOME  PLAN  TICKED  TO COPY  PROBLEMS  SKIPPED
images  planned  1     4       30 B     0         -
review it with `symbolon plan show images`, then `symbolon plan apply images --apply`
$ symbolon plan untick images --under raw
$ symbolon plan apply images --apply
```

- **The next run replaces the plan that waits.** What you ticked or unticked is kept for files that did not change since.
- **A backup that is not connected is skipped** and named, and the exit code is still 0. Without the source, or without any backup, nothing is compared: the exit code is 4, and the plan that waits stays. A location that is only compared is taken as it was last scanned, and the output says when that was.
- **Nothing is asked.** Where `scan` would ask, for example because another drive is at a location's place, the location counts as not connected. Scan it by hand to answer.
- **A plan that stopped halfway comes first.** Continue it with `plan apply images --apply`, take it back with `plan undo images`, or give up on the rest with `plan close images`. For `undo` and `close`, the name means the newest plan that was started, even if a newer one waits.

A saved comparison without backups makes no plan, and `job run` prints the totals as `diff --summary` does.

[ADR-0029](adr/0029-saved-comparisons.md) has the reasons.

### Run on a schedule

Symbolon has no background service; let the system start `job run`. `job list` then shows when it last ran, how it ended, which locations were not available and whether a plan waits. Look at it now and then: a scheduled run does not complain about a backup that is away. Use the full path of the program, which `command -v symbolon` prints.

With **systemd**, put two files in `~/.config/systemd/user/`. `symbolon-images.service`:

```ini
[Unit]
Description=Compare images with their backups

[Service]
Type=oneshot
ExecStart=/usr/bin/symbolon job run images --quiet
# 4: a drive is not connected, or a plan that stopped halfway waits for you.
SuccessExitStatus=4
```

and `symbolon-images.timer`:

```ini
[Unit]
Description=Compare images with their backups every evening

[Timer]
OnCalendar=20:00
Persistent=true

[Install]
WantedBy=timers.target
```

Then run `systemctl --user daemon-reload` and `systemctl --user enable --now symbolon-images.timer`. `Persistent` makes up for a run that was missed while the computer was off.

With **cron**, add a line with `crontab -e`. Only errors are mailed:

```text
0 20 * * * /usr/bin/symbolon job run images --quiet >/dev/null
```

With **Task Scheduler** on Windows:

```bat
schtasks /Create /TN "Symbolon images" /SC DAILY /ST 20:00 /TR "C:\Tools\symbolon.exe job run images --quiet"
```

These only make plans. To also apply what is ticked without looking at it, use a script. `--yes` answers the questions, and never applies changes that are not ticked:

```sh
set -e
run=$(symbolon job run images --quiet --json)
plan=$(printf '%s' "$run" | jq -r '.runs[0].plan // empty')
[ -z "$plan" ] || symbolon plan apply "$plan" --apply --yes
```

Keep `job run` on its own line as above. In a pipe, the shell would ignore its failure. `plan apply` exits with 1 if it left files alone.

### Find duplicates

```console
$ symbolon dupes laptop
GROUP  SIDE    SIZE  PATH
1      laptop  13 B  notes-copy.txt
1      laptop  13 B  notes.txt

laptop: 1 group, 2 files, 13 B could be freed
```

Groups are ordered by the space that keeping one copy would free. Lazy locations are hashed only where two files share a size. `--min-size` skips small files, and `--ignore <pattern>` skips paths as in `diff`.

### Phones

Symbolon reads Android phones over `adb`, without copying their files: a small scanner (the _agent_) is pushed to the phone, hashes there, sends back only the index, and is removed afterwards ([ADR-0017](adr/0017-android-over-adb.md)). Turn on USB debugging on the phone (Settings > Developer options), connect it, and accept the prompt on the phone.

```console
$ symbolon devices
SERIAL          STATE   MODEL     HINT
39151FDJH000LN  device  Pixel_10
$ symbolon location add phone adb:39151FDJH000LN:/sdcard/DCIM
$ symbolon scan phone
phone: hashing on the phone with the agent
LABEL  STATUS     FILES  SIZE     HASHED            REUSED  WARNINGS  TIME
phone  completed  1084   2.6 GiB  1084 (2.6 GiB)    0       1         12.1 s
```

- **The phone's location.** A phone location is written `adb:<serial>:<path>`; `adb::<path>` picks the only connected phone. `/sdcard` is the phone's internal shared storage, the files a file manager shows as "Internal storage" (`DCIM`, `Download`, `Pictures`), even on phones without an SD card slot. The name is historical. The phone is recognized by its hardware serial, so after it reconnects under another serial (for example over Wi-Fi) `scan` follows it like a pendrive at a new mount point.
- **Phones that aren't ready.** When a phone is not ready, `devices` and `scan` say what to do: accept the USB debugging prompt, fix USB permissions, or reconnect.
- **The agent.** It ships next to `symbolon` in the release archives. Symbolon looks for it in `SYMBOLON_AGENT`, then next to the executable, then in `../libexec/symbolon/`.
- **Without the agent.** Without an agent, or on a phone that cannot run it (not arm64, `/data/local/tmp` not executable), Symbolon falls back to the phone's own `find`, `stat`, `readlink` and `sha256sum` and says why. That fallback can only compute SHA-256 digests, so such phones need `--algo sha256` (and only compare with other SHA-256 locations).
- **Paths that need root.** Folders such as `Android/data` usually cannot be read without root. They are reported as warnings, not errors.

### Export and compare elsewhere

A location can be taken to another computer as a single `.symbolon` file, to compare against it there without the disk:

```sh
symbolon export backup -o backup.symbolon
# on the other computer:
symbolon import backup.symbolon
symbolon diff laptop backup
```

An imported location compares like any other but cannot be scanned there. Importing again updates it if the file holds a newer scan. When an import is ambiguous, `import` stops with exit code 4 and says which choice resolves it. That happens, for example, when the label belongs to a location scanned on this computer or to another device. The choices are `--as <label>` to import under a new label, `--replace` to replace the existing location's data, `--into <label>` to update the location that is the same device, or `--force` to accept an older scan. Replacing or updating a location scanned on this computer turns it into an imported location, which is no longer scanned there. [ADR-0005](adr/0005-export-format-and-import-conflicts.md) and [ADR-0014](adr/0014-imports-and-local-locations.md) have the full rules.

## Output for scripts

Results go to stdout; progress, warnings and errors go to stderr, so piping is safe. `--quiet` turns progress and warnings off.

`--format json` (or `--json`) and `--format csv` are stable for scripts: field names only change in a minor release with a changelog entry marked **Breaking**, and almost always only by adding fields (0.7 renamed `diff`'s `files` to `entries`; see below). Sizes are bytes, times are RFC 3339 in UTC, digests are lowercase hex, and paths are written with `/`, with bytes that are not valid UTF-8 escaped as `%XX`. The table format is for people and may change; it shows control characters in file names (which could otherwise drive the terminal) as `%XX`, while JSON and CSV keep them exact.

```console
$ symbolon diff laptop backup --json | jq -r '.rows[] | select(.category == "only_in") | .key'
2019.txt
notes-copy.txt
$ symbolon diff laptop backup --format csv --only different | cut -d, -f4,5
side,path
laptop,draft.txt
backup,draft.txt
$ symbolon dupes laptop --json | jq '.totals[].redundant_bytes'
13
```

`diff --json` returns `{sides, summary, rows}`. The summary gives `rows`, `entries`, `bytes` and `assumed_rows` per category. Each row has a `category`, a `key` (its path) and `entries`, at least one per location it is in (several for collisions and case variants), each with `side`, `path`, `kind` (`file`, `dir` or `symlink`), `size` (of a file; a symlink's is the length of its target, a folder's 0), `digest` and `target` (a symlink's target, escaped like paths; `null` otherwise or when unknown). CSV has one line per entry, with a `row` number grouping them. Before 0.7, `entries` was called `files` in both the summary and the rows, and CSV had no `kind` and `target` columns.

## Exit codes

| Code | Meaning                                                                                                                                                                                                                                                 |
| ---- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 0    | Success. For `diff`: everything compared is identical.                                                                                                                                                                                                  |
| 1    | `diff` found differences (anything not identical, including unverified files). `plan apply`, `plan undo` and `quarantine`: some files were left alone, or a backup was given up on.                                                                     |
| 2    | Invalid command line.                                                                                                                                                                                                                                   |
| 3    | Error: unknown label, unreadable catalog, mixed hash algorithms, I/O failure.                                                                                                                                                                           |
| 4    | Needs a choice: an import conflict, a location already being scanned, a missing `--yes`, a device that is ambiguous, replaced or not connected; a saved comparison that is already running, has an unfinished plan, or lacks its source or all backups. |
| 130  | Stopped with Ctrl-C after cleaning up.                                                                                                                                                                                                                  |

So `symbolon diff laptop backup --quiet --summary >/dev/null && echo "backup is current"` works as a check in scripts.
