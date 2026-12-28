//! Quarantine of a location: list, restore, empty.

use super::{State, blocking};
use crate::dto::Num;
use crate::error::ApiError;
use crate::quarantine::{QuarantineResult, QuarantineRunView, QuarantinedFileView};

#[tauri::command]
#[specta::specta]
pub(crate) async fn quarantine_runs(
    state: State<'_>,
    label: String,
) -> Result<Vec<QuarantineRunView>, ApiError> {
    blocking(&state, move |s| s.quarantine_runs(&label)).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn quarantine_file_count(
    state: State<'_>,
    label: String,
    run: String,
) -> Result<Num<u64>, ApiError> {
    blocking(&state, move |s| {
        s.quarantine_file_count(&label, &run).map(Num)
    })
    .await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn quarantine_files(
    state: State<'_>,
    label: String,
    run: String,
    offset: Num<u64>,
    limit: u32,
) -> Result<Vec<QuarantinedFileView>, ApiError> {
    blocking(&state, move |s| {
        s.quarantine_files(&label, &run, offset.0, limit)
    })
    .await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn quarantine_restore(
    state: State<'_>,
    label: String,
    run: String,
) -> Result<QuarantineResult, ApiError> {
    blocking(&state, move |s| s.quarantine_restore(&label, &run)).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn quarantine_empty(
    state: State<'_>,
    label: String,
    runs: Vec<String>,
) -> Result<QuarantineResult, ApiError> {
    blocking(&state, move |s| s.quarantine_empty(&label, &runs)).await
}
