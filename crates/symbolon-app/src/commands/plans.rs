//! Plans: list, make, review, discard.

use super::{State, blocking};
use crate::dto::Num;
use crate::error::ApiError;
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
