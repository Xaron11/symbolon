# 0028. Safe writes

- **Status:** Accepted
- **Date:** 2026-12-27

## Context

Until M7 Symbolon only reads. Spec §8 lists what writes must respect: a reviewable plan, a dry run by default, no deletion, verification after copying, a journal, and checks for the wrong drive and for stale files. It leaves open how a location without a fingerprint is recognized, where quarantined files live, what the journal records, and what happens after a crash.

The people it is for keep backups on local drives, pendrives and Samba shares. Shares, and every drive on Windows until M8, have no fingerprint ([ADR-0016](0016-device-fingerprints.md)). When one is not mounted, an empty folder is often left at its root, which today scans as "every file was deleted".

## Decision

### Plans

1. **A plan is made from a comparison** and stored in the catalog. Each side has a role: source, backup or compare only. Only backups are written to. Phones and imported locations cannot be backups.
2. **Nothing is applied without approval by default.** Core refuses with typed errors and never asks. A client may offer an explicit switch that answers the question in advance (`--yes`), and it never applies actions the user left unticked.
3. **A source or backup needs a completed scan.** Without one, the comparison would take the location for empty. For the same reason, a source folder with nothing recorded beneath it is refused, and a path that the source's last scan could not read is reported as a problem, never planned as removed.

### Recognizing a location

4. **Location ID.** Applying a plan writes `.symbolon/location.json`, holding a random ID, into the root of each backup, and records the ID in the catalog. A location without a fingerprint is at its root only if the recorded ID is there. The first time, the user confirms that the folder is the right one. Right before the ID is written, the folder is opened and checked again, so an empty mount point that a drive just left behind gets none. A recorded ID that is missing is only written again where the fingerprint shows that it is the right drive.
5. **An empty root is suspicious.** If a location has neither a fingerprint nor an ID, its root is empty and its last scan found entries, it counts as not mounted. Scans refuse it unless told to accept it.
6. **Reserved names.** Scans skip `.symbolon/` in the location root, and files starting with `.symbolon-tmp-` anywhere.

### Writing

7. **Beneath the root only.** Every folder on the way is opened without following links, as [ADR-0015](0015-opening-files-beneath-the-root.md) does for reading.
8. **Copies are verified.** A file is written under a temporary name in its destination folder, flushed, read back and hashed, then renamed into place. The catalog keeps the hash for the source file too, so comparing it with its copy reads neither again. It keeps the modification time, but not owners or extended attributes. Permissions are an option of the plan, off by default: shares and FAT drives often report the same ones for every file. Where the backup cannot store them, and on Windows, files are copied without them and the result says how many. Set-user-ID, set-group-ID and sticky bits are never copied, and the owner can always read a copy.
9. **Nothing is replaced.** The final rename fails if the name is taken. Filesystems without such a rename (FAT and some shares) get a check followed by a rename. A file that another program creates between the two would be lost. Where hard links work, the file gets its new name as a second link and then loses the old one; a file that another program puts under the old name between the two would be lost. Symbolon's own processes exclude each other with the location lock ([ADR-0012](0012-scan-lock.md)).
10. **Stale files are skipped.** Source and destination must still have the size, modification time and kind that the plan recorded.

### Quarantine

11. **Removed and replaced files move** to `.symbolon/quarantine/<run>/files/<original path>` in the same location. A manifest line is written and flushed before each move, so files can be restored without the catalog.
12. **Emptying the quarantine is the only permanent deletion**, and it only happens on request. It deletes only files that the manifest lists, and refuses runs of a plan that is not finished.

### Journal and recovery

13. **The plan's actions are the journal.** Each one records its status before the step it describes. These writes use `synchronous = FULL`, because the catalog's usual `NORMAL` can lose the last commits when the power fails. Plans stay when their location is removed from the catalog.
14. **After a crash, the disk decides.** Recovery compares the files it finds with the states the journal recorded, and finishes or takes back the action. If they match neither, it leaves those files alone and reports what it found. Its own temporary files are removed.
15. **Undo** works through finished actions in reverse. Files changed since then are left alone and reported. What the plan had written moves to a quarantine run of its own, named after the first with `-undo` added. Folders are recorded once the plan has created them, and undo removes those that are empty at the end. A crash between creating and recording a folder leaves it there.
16. **A plan that cannot be finished can be closed** ([ADR-0029](0029-saved-comparisons.md)). What was done stays, what was not started is skipped, and it can still be undone on the backups that are there.

## Consequences

- Symbolon leaves one folder, `.symbolon/`, in each backup.
- Quarantined files use space on the backup until the quarantine is emptied.
- Reading a file back may be answered from the operating system's cache, or the drive's own. Symbolon asks the system to drop its cached pages where it can, but cannot rule out every cache.
- A plan is only as current as the scans it was made from; checking each file again before acting limits what a stale plan can do to skipping.
- Copying a drive also copies its location ID. Two such copies are not told apart, as with filesystem UUIDs in ADR-0016.
- Revisit rule 9 if a safe way to rename without replacing appears for FAT and network shares.
