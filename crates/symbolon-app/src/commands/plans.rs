//! Plans: list, make, review, discard.

use tauri::ipc::Channel;

use super::{State, blocking};
use crate::dto::Num;
use crate::error::ApiError;
use crate::plan_runs::{PlanLeft, PlanUpdate, RunMode};
use crate::plans::{
    ActionFilterView, ActionView, BackupView, NewPlanRequest, PlanHeaderView, PlanView, TickRequest,
};

#[tauri::command]
#[specta::specta]
pub(crate) async fn plans_list(
    state: State<'_>,
    offset: Num<u64>,
    limit: u32,
) -> Result<Vec<PlanHeaderView>, ApiError> {
    blocking(&state, move |s| s.plans_list(offset.0, limit)).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn plans_count(state: State<'_>) -> Result<Num<u64>, ApiError> {
    blocking(&state, |s| s.plans_count().map(Num)).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn plan_get(state: State<'_>, id: Num<i64>) -> Result<PlanView, ApiError> {
    blocking(&state, move |s| s.plan_get(id.0)).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn plan_backups(
    state: State<'_>,
    id: Num<i64>,
) -> Result<Vec<BackupView>, ApiError> {
    blocking(&state, move |s| s.plan_backups(id.0)).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn plan_discard(state: State<'_>, id: Num<i64>) -> Result<(), ApiError> {
    blocking(&state, move |s| s.plan_discard(id.0)).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn plan_action_count(
    state: State<'_>,
    id: Num<i64>,
    filter: ActionFilterView,
) -> Result<Num<u64>, ApiError> {
    blocking(&state, move |s| s.plan_action_count(id.0, filter).map(Num)).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn plan_actions(
    state: State<'_>,
    id: Num<i64>,
    filter: ActionFilterView,
    offset: Num<u64>,
    limit: u32,
) -> Result<Vec<ActionView>, ApiError> {
    blocking(&state, move |s| {
        s.plan_actions(id.0, filter, offset.0, limit)
    })
    .await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn plan_tick(
    state: State<'_>,
    id: Num<i64>,
    request: TickRequest,
    ticked: bool,
) -> Result<Num<u64>, ApiError> {
    blocking(&state, move |s| s.plan_tick(id.0, request, ticked).map(Num)).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn plan_create(
    state: State<'_>,
    request: NewPlanRequest,
) -> Result<Num<i64>, ApiError> {
    blocking(&state, move |s| s.plan_create(request).map(Num)).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn plan_left(
    state: State<'_>,
    id: Num<i64>,
    mode: RunMode,
) -> Result<PlanLeft, ApiError> {
    blocking(&state, move |s| s.plan_left(id.0, mode)).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn plan_start(
    state: State<'_>,
    id: Num<i64>,
    token: u32,
    confirmed: Vec<String>,
    on_update: Channel<PlanUpdate>,
) -> Result<(), ApiError> {
    blocking(&state, move |s| {
        s.plan_start(id.0, token, confirmed, Box::new(on_update))
    })
    .await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn plan_undo(
    state: State<'_>,
    id: Num<i64>,
    confirmed: Vec<String>,
    on_update: Channel<PlanUpdate>,
) -> Result<(), ApiError> {
    blocking(&state, move |s| {
        s.plan_undo(id.0, confirmed, Box::new(on_update))
    })
    .await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn plan_attach(
    state: State<'_>,
    id: Num<i64>,
    on_update: Channel<PlanUpdate>,
) -> Result<(), ApiError> {
    blocking(&state, move |s| s.runs.attach(id.0, Box::new(on_update))).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn plan_cancel(state: State<'_>, id: Num<i64>) -> Result<(), ApiError> {
    blocking(&state, move |s| s.runs.cancel(id.0)).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn plans_running(state: State<'_>) -> Result<Vec<PlanUpdate>, ApiError> {
    blocking(&state, |s| Ok(s.plans_running())).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn plans_unfinished(state: State<'_>) -> Result<Vec<Num<i64>>, ApiError> {
    blocking(&state, |s| {
        Ok(s.plans_unfinished()?.into_iter().map(Num).collect())
    })
    .await
}
