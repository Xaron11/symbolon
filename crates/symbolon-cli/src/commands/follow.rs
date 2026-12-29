//! Before a location's files are read: follow its device when it moved, and ask when it is
//! not clear which directory is the location (ADR-0016).

use std::path::Path;

use symbolon_core::catalog::{Catalog, LocationRoot, Whereabouts};

use crate::output;
use crate::prompt;

/// Whether a location can be read now.
pub(super) enum Ready {
    Yes,
    /// Its root is empty, and the user said that is right.
    Empty,
    /// Not read, and why.
    Skip(String),
}

/// What `scan` does with a location's whereabouts. A missing root is left for the scan to
/// report unless `skip_missing` (scanning every location: unplugged devices are normal).
pub(super) fn prepare(
    catalog: &Catalog,
    label: &str,
    accept_other: bool,
    skip_missing: bool,
    quiet: bool,
) -> anyhow::Result<Ready> {
    Ok(match catalog.locate(label)? {
        Whereabouts::Moved { from, to } => {
            follow(catalog, label, &from, &to, quiet)?;
            Ready::Yes
        }
        Whereabouts::Ambiguous { root, candidates } => {
            let options: Vec<String> = candidates.iter().map(|c| shown(c)).collect();
            if !prompt::interactive() {
                return Ok(Ready::Skip(format!(
                    "location {label:?} is not at {}, and its device is mounted at several places: \
                     {}; choose one with `symbolon location set {label} --root <PATH>`",
                    shown(&root),
                    options.join(", ")
                )));
            }
            let question = format!(
                "Location {label:?} is not at {}, and its device is mounted at several places.",
                shown(&root)
            );
            match prompt::choose(&question, &options)?.and_then(|i| candidates.get(i)) {
                Some(choice) => {
                    follow(catalog, label, &root, choice, quiet)?;
                    Ready::Yes
                }
                None => Ready::Skip(format!("{label}: no directory chosen")),
            }
        }
        Whereabouts::OtherDevice {
            root,
            expected,
            found,
        } => {
            let found = found.map_or_else(
                || "a directory without a device ID".to_owned(),
                |f| format!("device {f}"),
            );
            let question = format!(
                "Location {label:?} expects device {expected} at {}, but {found} is there. \
                 Scan it as {label:?}, replacing what is recorded?",
                shown(&root)
            );
            let refusal = format!(
                "location {label:?} expects device {expected} at {}, but {found} is there; \
                 plug its device in, or pass --yes to scan what is there as {label:?}",
                shown(&root)
            );
            if let Some(skip) = declined(label, accept_other, &question, refusal)? {
                return Ok(skip);
            }
            accept(catalog, label, &root, &found, quiet)?;
            Ready::Yes
        }
        Whereabouts::WrongMarker { root } => {
            let state = format!(
                "location {label:?} is not at {}: its ID (.symbolon/location.json) is not there",
                shown(&root)
            );
            let question = format!("{state}. Scan it as {label:?}, replacing what is recorded?");
            let refusal = format!(
                "{state}; mount its drive or share, or pass --yes to scan what is there as \
                 {label:?}"
            );
            if let Some(skip) = declined(label, accept_other, &question, refusal)? {
                return Ok(skip);
            }
            accept(catalog, label, &root, "the directory", quiet)?;
            Ready::Yes
        }
        Whereabouts::LooksUnmounted { root } => {
            let state = format!(
                "location {label:?} looks unmounted: {} is empty, but files were recorded there",
                shown(&root)
            );
            let question = format!("{state}. Scan it anyway, recording them as gone?");
            let refusal = format!(
                "{state}; mount its drive or share, or pass --yes if the files are really gone"
            );
            declined(label, accept_other, &question, refusal)?.unwrap_or(Ready::Empty)
        }
        Whereabouts::Missing(root) if skip_missing => Ready::Skip(format!(
            "{label}: skipped, {} is not available",
            shown(&root)
        )),
        _ => Ready::Yes,
    })
}

/// Asks `question` unless `accept` answers it already. `None` means yes; without a terminal,
/// the answer is `refusal`.
fn declined(
    label: &str,
    accept: bool,
    question: &str,
    refusal: String,
) -> anyhow::Result<Option<Ready>> {
    if accept {
        return Ok(None);
    }
    if !prompt::interactive() {
        return Ok(Some(Ready::Skip(refusal)));
    }
    Ok(if prompt::yes(question)? {
        None
    } else {
        Some(Ready::Skip(format!("{label}: not scanned")))
    })
}

/// Takes what is at `root` as the location from now on.
fn accept(
    catalog: &Catalog,
    label: &str,
    root: &Path,
    found: &str,
    quiet: bool,
) -> anyhow::Result<()> {
    catalog.relocate(label, root)?;
    if !quiet {
        eprintln!("{label}: using {found} at {}", shown(root));
    }
    Ok(())
}

/// Follows a location whose device moved, without asking: the device is unambiguous.
pub(super) fn follow_moves(catalog: &Catalog, label: &str, quiet: bool) -> anyhow::Result<()> {
    if let Whereabouts::Moved { from, to } = catalog.locate(label)? {
        follow(catalog, label, &from, &to, quiet)?;
    }
    Ok(())
}

fn follow(
    catalog: &Catalog,
    label: &str,
    from: &Path,
    to: &Path,
    quiet: bool,
) -> anyhow::Result<()> {
    catalog.relocate(label, to)?;
    if !quiet {
        followed(label, from, to);
    }
    Ok(())
}

pub(super) fn followed(label: &str, from: &Path, to: &Path) {
    eprintln!(
        "{label}: its device is now at {} (was {}); following it",
        shown(to),
        shown(from)
    );
}

/// A path as `location list` shows roots: without Windows' `\\?\` prefix, control
/// characters escaped.
pub(super) fn shown(path: &Path) -> String {
    let display = LocationRoot::Local(path.to_path_buf()).display();
    output::printable(&display).into_owned()
}
