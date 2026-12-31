//! The location ID: `.symbolon/location.json` in a location's root (ADR-0028).

use std::ffi::OsStr;
use std::io::{self, Read as _, Write as _};
use std::path::Path;

use rusqlite::params;
use serde::{Deserialize, Serialize};

use super::ExecError;
use crate::beneath::Dir;
use crate::catalog::{Catalog, CatalogError, Location, Whereabouts};
use crate::source::reserved::{RESERVED_DIR, TEMP_PREFIX};

const FILE: &str = "location.json";
const VERSION: u32 = 1;
/// Far more than the file needs; what is there may be anything.
const MAX_LEN: u64 = 4_096;

#[derive(Serialize, Deserialize)]
struct Marker {
    version: u32,
    id: String,
}

/// The ID in `root`; `None` if there is none that this version understands.
pub(crate) fn read_marker(root: &Path) -> io::Result<Option<String>> {
    match Dir::open(root, Path::new(""), false) {
        Err(e) if is_absent(&e) => Ok(None),
        root => marker_in(&root?),
    }
}

fn marker_in(root: &Dir) -> io::Result<Option<String>> {
    let file = root
        .child(OsStr::new(RESERVED_DIR), false)
        .and_then(|dir| dir.read(OsStr::new(FILE)));
    let file = match file {
        Err(e) if is_absent(&e) => return Ok(None),
        file => file?,
    };
    let mut text = Vec::new();
    file.take(MAX_LEN).read_to_end(&mut text)?;
    Ok(serde_json::from_slice::<Marker>(&text)
        .ok()
        .filter(|marker| marker.version == VERSION)
        .map(|marker| marker.id))
}

fn is_absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// Makes sure `root` holds an ID and the catalog knows it, and returns the location with it. An ID
/// that is already there is kept, so several catalogs can share a drive.
///
/// The caller found the location at `root`, but its drive may be gone since, leaving an empty mount
/// point. An ID written there would make that folder pass for the location from then on.
pub(crate) fn ensure_marker(
    catalog: &Catalog,
    label: &str,
    root: &Path,
) -> Result<Location, ExecError> {
    let failed = |source| ExecError::Io {
        context: format!("cannot write the location ID in {}", root.display()),
        source,
    };
    let location = catalog.location(label)?;
    let not_here = |whereabouts| ExecError::NotHere {
        label: label.to_owned(),
        whereabouts,
    };
    // Opened before the check and used for everything after it, so what is written goes to the
    // folder that was checked, even if the drive goes away now.
    let dir = Dir::open(root, Path::new(""), false);
    match catalog.locate_location(&location)? {
        Whereabouts::Here(found) if found == root => {}
        whereabouts => return Err(not_here(whereabouts)),
    }
    let dir = dir.map_err(failed)?;
    let found = marker_in(&dir).map_err(failed)?;
    // The drive may also have come back between opening the folder and the check.
    if location.fingerprint.is_none() {
        let root = root.to_path_buf();
        if location.marker.is_some() {
            if found != location.marker {
                return Err(not_here(Whereabouts::WrongMarker { root }));
            }
        } else if dir.names().map_err(failed)?.is_empty() && catalog.has_entries(&location)? {
            return Err(not_here(Whereabouts::LooksUnmounted { root }));
        }
    }

    let id = if let Some(id) = found {
        id
    } else {
        let id = location.marker.clone().map_or_else(new_id, Ok);
        let id = id.map_err(failed)?;
        write_marker(&dir, &id).map_err(failed)?;
        id
    };
    if location.marker.as_ref() == Some(&id) {
        return Ok(location);
    }
    catalog
        .connect()?
        .execute(
            "UPDATE locations SET marker = ?2 WHERE id = ?1",
            params![location.id.get(), id],
        )
        .map_err(CatalogError::from)?;
    Ok(catalog.location(label)?)
}

fn new_id() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

/// Fails if there is a file already, even one that cannot be understood: a newer version of
/// Symbolon may have written it.
fn write_marker(root: &Dir, id: &str) -> io::Result<()> {
    let marker = Marker {
        version: VERSION,
        id: id.to_owned(),
    };
    let mut text = serde_json::to_vec(&marker)?;
    text.push(b'\n');
    let dir = root.child(OsStr::new(RESERVED_DIR), true)?;
    let temp = format!("{TEMP_PREFIX}{id}");
    let temp = OsStr::new(&temp);
    let mut file = dir.create_new(temp, false)?;
    let written = file
        .write_all(&text)
        .and_then(|()| file.sync_all())
        .and_then(|()| {
            drop(file);
            dir.rename_new(temp, &dir, OsStr::new(FILE))
        });
    if written.is_err() {
        dir.remove_file(temp).ok();
    }
    written?;
    dir.sync()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::catalog::NewLocation;
    use crate::identity::{Mount, Volumes};
    use crate::scan::{ScanError, ScanOptions, Scanner};

    /// A computer whose filesystems have no fingerprints.
    struct NoMounts;

    impl Volumes for NoMounts {
        fn mounts(&self) -> io::Result<Vec<Mount>> {
            Ok(Vec::new())
        }
    }

    /// A computer with a drive that has a fingerprint, while it is plugged in.
    #[derive(Default)]
    struct OneDrive(Mutex<Option<PathBuf>>);

    impl Volumes for OneDrive {
        fn mounts(&self) -> io::Result<Vec<Mount>> {
            let mounted = self.0.lock().unwrap().clone();
            Ok(mounted
                .into_iter()
                .map(|mount_point| Mount {
                    uuid: Some("1234-ABCD".to_owned()),
                    root: b"/".to_vec(),
                    mount_point,
                })
                .collect())
        }
    }

    struct Share {
        _dir: tempfile::TempDir,
        catalog: Catalog,
        root: PathBuf,
    }

    fn share() -> Share {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(dir.path().join("catalog.db"))
            .unwrap()
            .with_volumes(Arc::new(NoMounts));
        let root = dir.path().join("share");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a"), "a").unwrap();
        catalog
            .add_location(NewLocation::local("share", &root))
            .unwrap();
        let root = fs::canonicalize(root).unwrap();
        ensure_marker(&catalog, "share", &root).unwrap();
        Share {
            _dir: dir,
            catalog,
            root,
        }
    }

    impl Share {
        fn file(&self) -> PathBuf {
            self.root.join(".symbolon/location.json")
        }

        fn whereabouts(&self) -> Whereabouts {
            self.catalog.locate("share").unwrap()
        }
    }

    #[test]
    fn the_id_is_written_once_and_recorded() {
        let s = share();
        let written = fs::read_to_string(s.file()).unwrap();
        let location = s.catalog.location("share").unwrap();
        let id = location.marker.clone().unwrap();
        assert_eq!(id.len(), 32);
        assert_eq!(written, format!("{{\"version\":1,\"id\":\"{id}\"}}\n"));
        assert_eq!(read_marker(&s.root).unwrap(), Some(id));
        ensure_marker(&s.catalog, "share", &s.root).unwrap();
        assert_eq!(fs::read_to_string(s.file()).unwrap(), written);
        assert_eq!(fs::read_dir(s.root.join(".symbolon")).unwrap().count(), 1);
        assert_eq!(s.whereabouts(), Whereabouts::Here(s.root.clone()));
    }

    #[test]
    fn an_id_already_there_is_adopted() {
        let s = share();
        let id = read_marker(&s.root).unwrap();
        assert!(id.is_some());
        let other = Catalog::open(s.root.with_file_name("other.db"))
            .unwrap()
            .with_volumes(Arc::new(NoMounts));
        other
            .add_location(NewLocation::local("backup", &s.root))
            .unwrap();
        let location = ensure_marker(&other, "backup", &s.root).unwrap();
        assert_eq!(location.marker, id);
        assert_eq!(other.location("backup").unwrap(), location);
    }

    #[test]
    fn a_missing_marker_is_the_wrong_place() {
        let s = share();
        let wrong = Whereabouts::WrongMarker {
            root: s.root.clone(),
        };
        for contents in [
            None,
            Some("not json"),
            Some("{\"version\":1,\"id\":\"00000000000000000000000000000000\"}"),
        ] {
            match contents {
                Some(text) => fs::write(s.file(), text).unwrap(),
                None => fs::remove_file(s.file()).unwrap(),
            }
            assert_eq!(s.whereabouts(), wrong, "{contents:?}");
        }
        let refused = Scanner::start(&s.catalog, "share", ScanOptions::default());
        assert!(matches!(refused, Err(ScanError::WrongMarker { label, .. }) if label == "share"));

        // Accepting the folder takes the ID that is there.
        s.catalog.relocate("share", &s.root).unwrap();
        assert_eq!(s.whereabouts(), Whereabouts::Here(s.root.clone()));
        fs::remove_dir_all(s.root.join(".symbolon")).unwrap();
        s.catalog.relocate("share", &s.root).unwrap();
        assert_eq!(s.catalog.location("share").unwrap().marker, None);
        assert_eq!(s.whereabouts(), Whereabouts::Here(s.root.clone()));
    }

    #[test]
    fn a_marker_from_a_copied_drive_still_matches() {
        let s = share();
        let copy = s.root.with_file_name("copy");
        fs::create_dir_all(copy.join(".symbolon")).unwrap();
        fs::copy(s.file(), copy.join(".symbolon/location.json")).unwrap();
        fs::remove_dir_all(&s.root).unwrap();
        fs::rename(&copy, &s.root).unwrap();
        assert_eq!(s.whereabouts(), Whereabouts::Here(s.root.clone()));
    }

    /// What an unplugged drive leaves behind.
    fn empty_mount_point(root: &Path) {
        fs::rename(root, root.with_file_name("unplugged")).unwrap();
        fs::create_dir(root).unwrap();
    }

    fn holds_nothing(root: &Path) -> bool {
        fs::read_dir(root).unwrap().next().is_none()
    }

    fn scan(catalog: &Catalog, label: &str) {
        Scanner::start(catalog, label, ScanOptions::default())
            .unwrap()
            .wait()
            .unwrap();
    }

    #[test]
    fn a_known_id_is_not_written_into_an_empty_mount_point() {
        let s = share();
        let id = s.catalog.location("share").unwrap().marker;
        empty_mount_point(&s.root);
        let refused = ensure_marker(&s.catalog, "share", &s.root);
        assert!(
            matches!(
                refused,
                Err(ExecError::NotHere {
                    whereabouts: Whereabouts::WrongMarker { .. },
                    ..
                })
            ),
            "{refused:?}"
        );
        assert!(holds_nothing(&s.root));
        assert_eq!(s.catalog.location("share").unwrap().marker, id);
    }

    #[test]
    fn a_first_id_is_not_written_into_an_empty_mount_point() {
        let s = share();
        fs::remove_dir_all(s.root.join(".symbolon")).unwrap();
        s.catalog.relocate("share", &s.root).unwrap();
        scan(&s.catalog, "share");
        empty_mount_point(&s.root);
        let refused = ensure_marker(&s.catalog, "share", &s.root);
        assert!(
            matches!(
                refused,
                Err(ExecError::NotHere {
                    whereabouts: Whereabouts::LooksUnmounted { .. },
                    ..
                })
            ),
            "{refused:?}"
        );
        assert!(holds_nothing(&s.root));
        assert_eq!(s.catalog.location("share").unwrap().marker, None);
    }

    #[test]
    fn a_backup_that_was_empty_when_scanned_gets_an_id() {
        let s = share();
        let root = s.root.with_file_name("new");
        fs::create_dir(&root).unwrap();
        s.catalog
            .add_location(NewLocation::local("new", &root))
            .unwrap();
        scan(&s.catalog, "new");
        let location = ensure_marker(&s.catalog, "new", &root).unwrap();
        assert!(location.marker.is_some());
        assert_eq!(read_marker(&root).unwrap(), location.marker);
    }

    #[test]
    fn a_root_that_is_gone_is_not_created() {
        let s = share();
        fs::remove_dir_all(&s.root).unwrap();
        let refused = ensure_marker(&s.catalog, "share", &s.root);
        assert!(
            matches!(
                refused,
                Err(ExecError::NotHere {
                    whereabouts: Whereabouts::Missing(_),
                    ..
                })
            ),
            "{refused:?}"
        );
        assert!(!s.root.exists());
    }

    #[test]
    fn a_deleted_id_is_only_written_again_on_the_same_drive() {
        let s = share();
        let drive = Arc::new(OneDrive::default());
        *drive.0.lock().unwrap() = Some(s.root.clone());
        let catalog = s.catalog.clone().with_volumes(Arc::clone(&drive) as _);
        let location = catalog.relocate("share", &s.root).unwrap();
        assert!(location.fingerprint.is_some() && location.marker.is_some());

        fs::remove_dir_all(s.root.join(".symbolon")).unwrap();
        ensure_marker(&catalog, "share", &s.root).unwrap();
        assert_eq!(read_marker(&s.root).unwrap(), location.marker);

        *drive.0.lock().unwrap() = None;
        empty_mount_point(&s.root);
        let refused = ensure_marker(&catalog, "share", &s.root);
        assert!(
            matches!(
                refused,
                Err(ExecError::NotHere {
                    whereabouts: Whereabouts::OtherDevice { .. },
                    ..
                })
            ),
            "{refused:?}"
        );
        assert!(holds_nothing(&s.root));
    }
}
