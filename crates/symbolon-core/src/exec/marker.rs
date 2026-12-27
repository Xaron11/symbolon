//! The location ID: `.symbolon/location.json` in a location's root (ADR-0028).

use std::ffi::OsStr;
use std::io::{self, Read as _, Write as _};
use std::path::Path;

use rusqlite::params;
use serde::{Deserialize, Serialize};

use super::ExecError;
use crate::beneath::{self, Dir};
use crate::catalog::{Catalog, CatalogError, Location};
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
    let file = match beneath::open(root, &Path::new(RESERVED_DIR).join(FILE)) {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        file => file?,
    };
    let mut text = Vec::new();
    file.take(MAX_LEN).read_to_end(&mut text)?;
    Ok(serde_json::from_slice::<Marker>(&text)
        .ok()
        .filter(|marker| marker.version == VERSION)
        .map(|marker| marker.id))
}

/// Makes sure `root` holds an ID and the catalog knows it. An ID that is already there is kept,
/// so several catalogs can share a drive. The caller has checked that `root` is the location.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "called when a plan is applied (#240)")
)]
pub(crate) fn ensure_marker(
    catalog: &Catalog,
    location: &Location,
    root: &Path,
) -> Result<(), ExecError> {
    let failed = |source| ExecError::Io {
        context: format!("cannot write the location ID in {}", root.display()),
        source,
    };
    let id = if let Some(id) = read_marker(root).map_err(failed)? {
        id
    } else {
        let id = location.marker.clone().map_or_else(new_id, Ok);
        let id = id.map_err(failed)?;
        write_marker(root, &id).map_err(failed)?;
        id
    };
    if location.marker.as_ref() != Some(&id) {
        catalog
            .connect()?
            .execute(
                "UPDATE locations SET marker = ?2 WHERE id = ?1",
                params![location.id.get(), id],
            )
            .map_err(CatalogError::from)?;
    }
    Ok(())
}

fn new_id() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

/// Fails if there is a file already, even one that cannot be understood: a newer version of
/// Symbolon may have written it.
fn write_marker(root: &Path, id: &str) -> io::Result<()> {
    let marker = Marker {
        version: VERSION,
        id: id.to_owned(),
    };
    let mut text = serde_json::to_vec(&marker)?;
    text.push(b'\n');
    let dir = Dir::open(root, Path::new(RESERVED_DIR), true)?;
    let temp = format!("{TEMP_PREFIX}{id}");
    let temp = OsStr::new(&temp);
    let mut file = dir.create_new(temp)?;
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
    use std::sync::Arc;

    use super::*;
    use crate::catalog::{NewLocation, Whereabouts};
    use crate::identity::{Mount, Volumes};
    use crate::scan::{ScanError, ScanOptions, Scanner};

    /// A computer whose filesystems have no fingerprints.
    struct NoMounts;

    impl Volumes for NoMounts {
        fn mounts(&self) -> io::Result<Vec<Mount>> {
            Ok(Vec::new())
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
        let location = catalog
            .add_location(NewLocation::local("share", &root))
            .unwrap();
        let root = fs::canonicalize(root).unwrap();
        ensure_marker(&catalog, &location, &root).unwrap();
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
        ensure_marker(&s.catalog, &location, &s.root).unwrap();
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
        let location = other
            .add_location(NewLocation::local("backup", &s.root))
            .unwrap();
        ensure_marker(&other, &location, &s.root).unwrap();
        assert_eq!(other.location("backup").unwrap().marker, id);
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
}
