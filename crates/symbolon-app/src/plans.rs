//! Plans in the catalog: making, reading, ticking and discarding them (ADR-0028). Nothing here
//! changes files.

use serde::{Deserialize, Serialize};
use specta_typescript::Number;
use symbolon_core::catalog::LocationRoot;
use symbolon_core::exec::{free_space, needs_confirmation};
use symbolon_core::plan::{
    Action, ActionFilter, ActionKind, ActionStatus, Note, PlanHeader, PlanId, PlanInfo,
    PlanOptions, PlanRows, PlanSide, PlanStatus, PlanTotals, Plans, Role, Selection,
};
use symbolon_core::query::Page;

use crate::compare::ApiFilter;
use crate::dto::{LocationStatus, Num, epoch_ms};
use crate::error::ApiError;
use crate::state::AppState;

/// What a side of a plan is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub(crate) enum RoleView {
    Source,
    Backup,
    CompareOnly,
}

impl From<Role> for RoleView {
    fn from(role: Role) -> Self {
        match role {
            Role::Source => Self::Source,
            Role::Backup => Self::Backup,
            Role::CompareOnly => Self::CompareOnly,
        }
    }
}

impl From<RoleView> for Role {
    fn from(role: RoleView) -> Self {
        match role {
            RoleView::Source => Self::Source,
            RoleView::Backup => Self::Backup,
            RoleView::CompareOnly => Self::CompareOnly,
        }
    }
}

/// Where a plan is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
pub(crate) enum PlanStatusView {
    Draft,
    Applying,
    Applied,
    Undoing,
    Undone,
    Discarded,
}

impl From<PlanStatus> for PlanStatusView {
    fn from(status: PlanStatus) -> Self {
        match status {
            PlanStatus::Draft => Self::Draft,
            PlanStatus::Applying => Self::Applying,
            PlanStatus::Applied => Self::Applied,
            PlanStatus::Undoing => Self::Undoing,
            PlanStatus::Undone => Self::Undone,
            PlanStatus::Discarded => Self::Discarded,
        }
    }
}

/// What a change does to the backup, in the words of the review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub(crate) enum ChangeKind {
    NewFolder,
    New,
    Changed,
    Moved,
    /// A file only the backup has, which goes to its quarantine.
    Extra,
    /// Nothing is done; a person has to look.
    Problem,
}

impl From<ActionKind> for ChangeKind {
    fn from(kind: ActionKind) -> Self {
        match kind {
            ActionKind::CreateDir => Self::NewFolder,
            ActionKind::Copy => Self::New,
            ActionKind::Replace => Self::Changed,
            ActionKind::Move => Self::Moved,
            ActionKind::Quarantine => Self::Extra,
            ActionKind::Problem => Self::Problem,
        }
    }
}

impl From<ChangeKind> for ActionKind {
    fn from(kind: ChangeKind) -> Self {
        match kind {
            ChangeKind::NewFolder => Self::CreateDir,
            ChangeKind::New => Self::Copy,
            ChangeKind::Changed => Self::Replace,
            ChangeKind::Moved => Self::Move,
            ChangeKind::Extra => Self::Quarantine,
            ChangeKind::Problem => Self::Problem,
        }
    }
}

/// How far a change got; the steps in between count as running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
pub(crate) enum ActionStatusView {
    Planned,
    Running,
    Done,
    Skipped,
    Failed,
    Undone,
}

impl From<ActionStatus> for ActionStatusView {
    fn from(status: ActionStatus) -> Self {
        match status {
            ActionStatus::Planned => Self::Planned,
            ActionStatus::Started
            | ActionStatus::Copied
            | ActionStatus::Displacing
            | ActionStatus::Publishing => Self::Running,
            ActionStatus::Done => Self::Done,
            ActionStatus::Skipped => Self::Skipped,
            ActionStatus::Failed => Self::Failed,
            ActionStatus::Undone => Self::Undone,
        }
    }
}

/// Why a change needs a look, or what the problem is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
pub(crate) enum NoteView {
    BackupNewer,
    BackupEdited,
    KindClash,
    Collision,
    Unverified,
    Symlink,
    SeveralMatches,
    SourceUnread,
}

impl From<Note> for NoteView {
    fn from(note: Note) -> Self {
        match note {
            Note::BackupNewer => Self::BackupNewer,
            Note::BackupEdited => Self::BackupEdited,
            Note::KindClash => Self::KindClash,
            Note::Collision => Self::Collision,
            Note::Unverified => Self::Unverified,
            Note::Symlink => Self::Symlink,
            Note::SeveralMatches => Self::SeveralMatches,
            Note::SourceUnread => Self::SourceUnread,
        }
    }
}

/// One side of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlanSideView {
    pub(crate) label: String,
    /// Its folder when the plan was made, for display.
    pub(crate) root: String,
    /// The compared folder within the location; empty for all of it.
    pub(crate) subpath: String,
    pub(crate) role: RoleView,
    /// Whether its location was removed from the catalog since.
    pub(crate) removed: bool,
}

impl From<&PlanSide> for PlanSideView {
    fn from(side: &PlanSide) -> Self {
        Self {
            label: side.label.clone(),
            root: side.root.clone(),
            subpath: side.subpath.key().to_string(),
            role: side.role.into(),
            removed: side.location.is_none(),
        }
    }
}

/// A plan as a list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlanHeaderView {
    #[specta(type = Number)]
    pub(crate) id: i64,
    pub(crate) status: PlanStatusView,
    #[specta(type = Number)]
    pub(crate) created_ms: i64,
    /// When it was applied or undone.
    #[specta(type = Option<Number>)]
    pub(crate) finished_ms: Option<i64>,
    pub(crate) sides: Vec<PlanSideView>,
}

impl From<&PlanHeader> for PlanHeaderView {
    fn from(plan: &PlanHeader) -> Self {
        Self {
            id: plan.id.get(),
            status: plan.status.into(),
            created_ms: epoch_ms(plan.created_at),
            finished_ms: plan.finished_at.map(epoch_ms),
            sides: plan.sides.iter().map(Into::into).collect(),
        }
    }
}

impl From<&PlanInfo> for PlanHeaderView {
    fn from(plan: &PlanInfo) -> Self {
        Self {
            id: plan.id.get(),
            status: plan.status.into(),
            created_ms: epoch_ms(plan.created_at),
            finished_ms: plan.finished_at.map(epoch_ms),
            sides: plan.sides.iter().map(Into::into).collect(),
        }
    }
}

/// The changes of one kind on one backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GroupView {
    /// Index of the backup into the plan's sides.
    pub(crate) side: u32,
    pub(crate) kind: ChangeKind,
    #[specta(type = Number)]
    pub(crate) actions: u64,
    #[specta(type = Number)]
    pub(crate) bytes: u64,
    #[specta(type = Number)]
    pub(crate) ticked: u64,
    #[specta(type = Number)]
    pub(crate) ticked_bytes: u64,
    /// Changes that need a look before they are ticked.
    #[specta(type = Number)]
    pub(crate) noted: u64,
    #[specta(type = Number)]
    pub(crate) noted_ticked: u64,
}

impl From<&PlanTotals> for GroupView {
    fn from(total: &PlanTotals) -> Self {
        let totals = total.totals;
        Self {
            side: side_index(total.side),
            kind: total.kind.into(),
            actions: totals.actions,
            bytes: totals.bytes,
            ticked: totals.ticked,
            ticked_bytes: totals.ticked_bytes,
            noted: totals.noted,
            noted_ticked: totals.noted_ticked,
        }
    }
}

/// A plan with its totals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlanView {
    pub(crate) header: PlanHeaderView,
    /// Whether copies get the permissions of the source file.
    pub(crate) permissions: bool,
    pub(crate) groups: Vec<GroupView>,
    #[specta(type = Number)]
    pub(crate) done: u64,
    /// Changes left alone because a file was not as the plan recorded it.
    #[specta(type = Number)]
    pub(crate) left_alone: u64,
    #[specta(type = Number)]
    pub(crate) failed: u64,
}

/// Whether a side of a plan can be read or written now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub(crate) enum BackupState {
    Ready,
    /// A backup that nothing identifies yet: people have to say that it is the right folder.
    FirstTime,
    NotHere {
        status: LocationStatus,
    },
    /// Its location was removed from the catalog.
    Removed,
}

/// Where a side of a plan is now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackupView {
    /// Index into the plan's sides.
    pub(crate) side: u32,
    /// Its folder, when it is here.
    pub(crate) root: Option<String>,
    pub(crate) state: BackupState,
    /// Free space on a backup, when it is known.
    #[specta(type = Option<Number>)]
    pub(crate) free_bytes: Option<u64>,
}

/// One change of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ActionView {
    #[specta(type = Number)]
    pub(crate) id: i64,
    pub(crate) kind: ChangeKind,
    pub(crate) ticked: bool,
    pub(crate) note: Option<NoteView>,
    pub(crate) status: ActionStatusView,
    pub(crate) side: u32,
    /// Path key in the backup's location.
    pub(crate) path: String,
    /// Where a moved file is now.
    pub(crate) from: Option<String>,
    #[specta(type = Option<Number>)]
    pub(crate) size: Option<u64>,
    /// Why it was left alone or failed.
    pub(crate) detail: Option<String>,
}

impl From<&Action> for ActionView {
    fn from(action: &Action) -> Self {
        let source = action.source.as_ref();
        let state = source
            .and_then(|s| s.state.as_ref())
            .or(action.old.as_ref());
        Self {
            id: action.id,
            kind: action.kind.into(),
            ticked: action.ticked,
            note: action.note.map(Into::into),
            status: action.status.into(),
            side: side_index(action.target.side),
            path: action.target.path.key().to_string(),
            from: source
                .filter(|_| action.kind == ActionKind::Move)
                .map(|s| s.path.key().to_string()),
            size: state.map(|state| state.size),
            detail: action.detail.clone(),
        }
    }
}

/// Which changes to show; unset fields match everything.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ActionFilterView {
    pub(crate) kind: Option<ChangeKind>,
    pub(crate) side: Option<u32>,
    /// Only this path key in the backup's location and what is beneath it.
    pub(crate) under: Option<String>,
    /// Only changes that need a look, or only those that do not.
    pub(crate) noted: Option<bool>,
    pub(crate) ticked: Option<bool>,
    /// Only changes that were skipped or failed.
    pub(crate) left_alone: bool,
}

impl From<ActionFilterView> for ActionFilter {
    fn from(view: ActionFilterView) -> Self {
        let mut filter = Self::default()
            .kinds(view.kind.map(ActionKind::from))
            .under(view.under.unwrap_or_default());
        filter.side = view.side.map(|side| side as usize);
        filter.noted = view.noted;
        filter.ticked = view.ticked;
        if view.left_alone {
            filter = filter.statuses([ActionStatus::Skipped, ActionStatus::Failed]);
        }
        filter
    }
}

/// The changes to tick or untick.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, specta::Type)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub(crate) enum TickRequest {
    /// Everything a filter shows.
    Matching { filter: ActionFilterView },
    /// Single changes, by id.
    Actions { ids: Vec<Num<i64>> },
}

impl From<TickRequest> for Selection {
    fn from(request: TickRequest) -> Self {
        match request {
            TickRequest::Matching { filter } => Self::Matching(filter.into()),
            TickRequest::Actions { ids } => Self::Actions(ids.into_iter().map(|id| id.0).collect()),
        }
    }
}

/// Which rows of a comparison to plan.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, specta::Type)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub(crate) enum PlanRowsRequest {
    All,
    /// The rows a filter shows.
    Matching {
        filter: ApiFilter,
    },
    /// Picked rows, by key.
    Keys {
        keys: Vec<String>,
    },
}

impl From<PlanRowsRequest> for PlanRows {
    fn from(request: PlanRowsRequest) -> Self {
        match request {
            PlanRowsRequest::All => Self::All,
            PlanRowsRequest::Matching { filter } => Self::Matching(filter.into()),
            PlanRowsRequest::Keys { keys } => Self::Keys(keys.into_iter().collect()),
        }
    }
}

/// The Make a plan dialog.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NewPlanRequest {
    /// The open comparison to plan from.
    pub(crate) comparison: u32,
    /// One for each side of the comparison.
    pub(crate) roles: Vec<RoleView>,
    pub(crate) rows: PlanRowsRequest,
    /// Copy the permissions of the source files too.
    pub(crate) permissions: bool,
}

fn side_index(side: usize) -> u32 {
    u32::try_from(side).unwrap_or(u32::MAX)
}

impl AppState {
    fn plans(&self) -> Result<Plans, ApiError> {
        Ok(Plans::open(&self.catalog)?)
    }

    /// Plans, newest first.
    pub(crate) fn plans_list(
        &self,
        offset: u64,
        limit: u32,
    ) -> Result<Vec<PlanHeaderView>, ApiError> {
        let page = self.plans()?.headers(&Page::at(offset, limit))?;
        Ok(page.items.iter().map(Into::into).collect())
    }

    pub(crate) fn plans_count(&self) -> Result<u64, ApiError> {
        Ok(self.plans()?.total()?)
    }

    pub(crate) fn plan_get(&self, id: i64) -> Result<PlanView, ApiError> {
        let plans = self.plans()?;
        let info = plans.get(PlanId::from_i64(id))?;
        let count = |status| plans.count(info.id, &ActionFilter::default().statuses([status]));
        Ok(PlanView {
            header: PlanHeaderView::from(&info),
            permissions: info.permissions,
            groups: info.totals.iter().map(Into::into).collect(),
            done: count(ActionStatus::Done)?,
            left_alone: count(ActionStatus::Skipped)?,
            failed: count(ActionStatus::Failed)?,
        })
    }

    /// Where the source and the backups of a plan are now, in the plan's order. Reaching a
    /// sleeping drive or a share can take seconds.
    pub(crate) fn plan_backups(&self, id: i64) -> Result<Vec<BackupView>, ApiError> {
        let info = self.plans()?.get(PlanId::from_i64(id))?;
        let locations = self.catalog.locations()?;
        info.sides
            .iter()
            .enumerate()
            .filter(|(_, side)| side.role != Role::CompareOnly)
            .map(|(index, side)| {
                let mut view = BackupView {
                    side: side_index(index),
                    root: None,
                    state: BackupState::Removed,
                    free_bytes: None,
                };
                let found = locations.iter().find(|l| Some(l.id) == side.location);
                let Some(location) = found else {
                    return Ok(view);
                };
                let status = self.status(location)?;
                if status != LocationStatus::Connected {
                    view.state = BackupState::NotHere { status };
                    return Ok(view);
                }
                let backup = side.role == Role::Backup;
                view.root = Some(location.root.display());
                view.state = if backup && needs_confirmation(location) {
                    BackupState::FirstTime
                } else {
                    BackupState::Ready
                };
                if let (true, LocationRoot::Local(root)) = (backup, &location.root) {
                    view.free_bytes = free_space(root);
                }
                Ok(view)
            })
            .collect()
    }

    pub(crate) fn plan_action_count(
        &self,
        id: i64,
        filter: ActionFilterView,
    ) -> Result<u64, ApiError> {
        Ok(self.plans()?.count(PlanId::from_i64(id), &filter.into())?)
    }

    pub(crate) fn plan_actions(
        &self,
        id: i64,
        filter: ActionFilterView,
        offset: u64,
        limit: u32,
    ) -> Result<Vec<ActionView>, ApiError> {
        let page = self.plans()?.actions(
            PlanId::from_i64(id),
            &filter.into(),
            &Page::at(offset, limit),
        )?;
        Ok(page.items.iter().map(Into::into).collect())
    }

    /// Ticks or unticks changes of a draft and returns how many changed.
    pub(crate) fn plan_tick(
        &self,
        id: i64,
        request: TickRequest,
        ticked: bool,
    ) -> Result<u64, ApiError> {
        Ok(self
            .plans()?
            .tick(PlanId::from_i64(id), &request.into(), ticked)?)
    }

    pub(crate) fn plan_discard(&self, id: i64) -> Result<(), ApiError> {
        Ok(self.plans()?.discard(PlanId::from_i64(id))?)
    }

    /// Makes a plan from an open comparison and returns its id.
    pub(crate) fn plan_create(&self, request: NewPlanRequest) -> Result<i64, ApiError> {
        let plans = self.plans()?;
        let roles: Vec<Role> = request.roles.into_iter().map(Into::into).collect();
        let options = PlanOptions {
            permissions: request.permissions,
            ..PlanOptions::default()
        };
        let rows = request.rows.into();
        let id = self
            .comparisons
            .verified(request.comparison, |comparison| {
                plans.create_from(comparison, &rows, &roles, options)
            })??;
        Ok(id.get())
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::fs;
    use std::time::{Duration, Instant};

    use symbolon_core::catalog::{HashPolicy, NewLocation};
    use symbolon_core::scan::{ScanOptions, Scanner};

    use super::*;
    use crate::compare::{CompareRequest, SideRequest, VerifyUpdate};
    use crate::plan_runs::{PlanUpdate, RunMode};
    use crate::sink::testing::Collect;
    use crate::state::testing::state;

    /// Paths and contents of a folder's files.
    pub(crate) type Files<'a> = &'a [(&'a str, &'a str)];

    pub(crate) struct Fixture {
        pub(crate) dir: tempfile::TempDir,
        pub(crate) state: AppState,
        labels: Vec<String>,
    }

    /// Scanned folders `src` and `bak` with these files, all of one age.
    pub(crate) fn fixture(source: Files<'_>, backup: Files<'_>) -> Fixture {
        fixture_of(&[("src", source), ("bak", backup)])
    }

    /// Scanned folders with these labels and files, the source first.
    pub(crate) fn fixture_of(folders: &[(&str, Files<'_>)]) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path(), Vec::new());
        for (label, files) in folders {
            let root = dir.path().join(label);
            fs::create_dir(&root).unwrap();
            for (path, contents) in *files {
                let path = root.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, contents).unwrap();
                let file = fs::File::options().write(true).open(&path).unwrap();
                file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000))
                    .unwrap();
            }
            state
                .catalog
                .add_location(NewLocation::local(*label, &root).hash_policy(HashPolicy::Lazy))
                .unwrap();
            Scanner::start(&state.catalog, label, ScanOptions::default())
                .unwrap()
                .wait()
                .unwrap();
        }
        let labels = folders.iter().map(|(label, _)| (*label).to_owned());
        Fixture {
            labels: labels.collect(),
            dir,
            state,
        }
    }

    impl Fixture {
        /// Opens the comparison without waiting for its verification.
        pub(crate) fn open(&self) -> (u32, Collect<VerifyUpdate>) {
            let side = |label: &String| SideRequest {
                label: label.clone(),
                subpath: None,
            };
            let request = CompareRequest {
                sides: self.labels.iter().map(side).collect(),
                nfc: false,
                case_insensitive: false,
                fast_ms: None,
                duplicates: false,
            };
            let sink = Collect::default();
            let opened = self
                .state
                .comparisons
                .open(&self.state.catalog, request, Box::new(sink.clone()))
                .unwrap();
            (opened.id, sink)
        }

        /// Opens the comparison and waits until it is verified.
        pub(crate) fn verified(&self) -> u32 {
            let (comparison, _) = self.open();
            wait_until("the comparison is verified", || {
                !self.state.comparisons.is_verifying(comparison).unwrap()
            });
            comparison
        }

        /// The first folder is the source, the others are backups.
        pub(crate) fn request(&self, comparison: u32, rows: PlanRowsRequest) -> NewPlanRequest {
            let mut roles = vec![RoleView::Backup; self.labels.len()];
            roles[0] = RoleView::Source;
            NewPlanRequest {
                comparison,
                roles,
                rows,
                permissions: false,
            }
        }

        pub(crate) fn plan(&self, rows: PlanRowsRequest) -> Result<i64, ApiError> {
            self.state.plan_create(self.request(self.verified(), rows))
        }

        pub(crate) fn shown(&self, plan: i64, filter: ActionFilterView) -> Vec<ActionView> {
            self.state.plan_actions(plan, filter, 0, 100).unwrap()
        }

        /// Applies what is shown now, confirming every new backup.
        pub(crate) fn apply(&self, plan: i64) -> Collect<PlanUpdate> {
            let sink = Collect::default();
            let left = self.state.plan_left(plan, RunMode::Apply).unwrap();
            let confirmed = self.every_label();
            self.state
                .plan_start(plan, left.token, confirmed, Box::new(sink.clone()))
                .unwrap();
            sink
        }

        pub(crate) fn every_label(&self) -> Vec<String> {
            let locations = self.state.catalog.locations().unwrap();
            locations.into_iter().map(|l| l.label).collect()
        }

        pub(crate) fn read(&self, path: &str) -> Option<String> {
            fs::read_to_string(self.dir.path().join(path)).ok()
        }
    }

    fn is_end(update: &PlanUpdate) -> bool {
        matches!(
            update,
            PlanUpdate::Finished { .. } | PlanUpdate::Failed { .. }
        )
    }

    /// Waits for the run's last update.
    pub(crate) fn end(sink: &Collect<PlanUpdate>) -> PlanUpdate {
        wait_until("the run ends", || sink.all().iter().any(is_end));
        sink.all().into_iter().rfind(is_end).unwrap()
    }

    pub(crate) fn wait_until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "waited too long until {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::testing::fixture;
    use super::*;
    use crate::error::ErrorKind;

    fn paths(actions: &[ActionView]) -> Vec<&str> {
        actions.iter().map(|a| a.path.as_str()).collect()
    }

    #[test]
    fn a_plan_from_the_shown_comparison_replaces_the_changed_file() {
        let f = fixture(
            &[("same.txt", "same"), ("diff.txt", "aaaa")],
            &[("same.txt", "same"), ("diff.txt", "bbbb")],
        );
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        let view = f.state.plan_get(plan).unwrap();
        assert_eq!(view.header.status, PlanStatusView::Draft);
        let labels: Vec<_> = view.header.sides.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["src", "bak"]);
        let [group] = view.groups.as_slice() else {
            panic!("one group, not {:?}", view.groups);
        };
        assert_eq!((group.kind, group.side), (ChangeKind::Changed, 1));
        assert_eq!((group.actions, group.ticked, group.bytes), (1, 1, 4));
        let actions = f.shown(plan, ActionFilterView::default());
        assert_eq!(paths(&actions), ["diff.txt"]);
        assert_eq!((actions[0].ticked, actions[0].size), (true, Some(4)));
        assert_eq!(f.state.plans_count().unwrap(), 1);
        assert_eq!(f.state.plans_list(0, 10).unwrap(), [view.header]);
    }

    #[test]
    fn picked_keys_and_filters_limit_the_plan() {
        let f = fixture(&[("a.jpg", "1"), ("b.jpg", "2"), ("c.txt", "3")], &[]);
        let keys = vec!["b.jpg".to_owned()];
        let plan = f.plan(PlanRowsRequest::Keys { keys }).unwrap();
        assert_eq!(
            paths(&f.shown(plan, ActionFilterView::default())),
            ["b.jpg"]
        );
        let filter = ApiFilter {
            extension: Some("txt".into()),
            ..ApiFilter::default()
        };
        let plan = f.plan(PlanRowsRequest::Matching { filter }).unwrap();
        assert_eq!(
            paths(&f.shown(plan, ActionFilterView::default())),
            ["c.txt"]
        );
    }

    #[test]
    fn a_move_shows_where_the_file_is_now() {
        let f = fixture(&[("new/a", "content")], &[("old/a", "content")]);
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        let actions = f.shown(plan, ActionFilterView::default());
        assert_eq!(paths(&actions), ["new/a"]);
        assert_eq!(actions[0].kind, ChangeKind::Moved);
        assert_eq!(actions[0].from.as_deref(), Some("old/a"));
    }

    #[test]
    fn planning_waits_for_verification() {
        let files: Vec<(String, String)> = (0..600)
            .map(|i| (format!("f{i:04}"), "x".repeat(4096 + i)))
            .collect();
        let files: Vec<_> = files.iter().map(|(a, b)| (&**a, &**b)).collect();
        let f = fixture(&files, &files);
        let (comparison, _sink) = f.open();
        let refused = f
            .state
            .plan_create(f.request(comparison, PlanRowsRequest::All));
        let error = refused.unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidInput);
        assert!(error.message.contains("verified"), "{}", error.message);
        assert_eq!(f.state.plans_count().unwrap(), 0);
        f.state.comparisons.close(comparison).unwrap();
    }

    #[test]
    fn an_equal_pair_is_nothing_to_do() {
        let f = fixture(&[("a", "1")], &[("a", "1")]);
        let error = f.plan(PlanRowsRequest::All).unwrap_err();
        assert_eq!(error.kind, ErrorKind::NothingToDo);
    }

    #[test]
    fn ticks_change_the_totals() {
        let f = fixture(&[("a", "1"), ("d/b", "22")], &[("gone", "333")]);
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        let ticked = || -> Vec<(ChangeKind, u64)> {
            let view = f.state.plan_get(plan).unwrap();
            view.groups.iter().map(|g| (g.kind, g.ticked)).collect()
        };
        assert_eq!(ticked(), [(ChangeKind::New, 2), (ChangeKind::Extra, 0)]);
        let extra = ActionFilterView {
            kind: Some(ChangeKind::Extra),
            side: Some(1),
            noted: Some(false),
            ..ActionFilterView::default()
        };
        let matching = TickRequest::Matching { filter: extra };
        assert_eq!(f.state.plan_tick(plan, matching, true).unwrap(), 1);
        let under = ActionFilterView {
            under: Some("d".into()),
            ..ActionFilterView::default()
        };
        assert_eq!(f.state.plan_action_count(plan, under.clone()).unwrap(), 1);
        let ids = f
            .shown(plan, under)
            .iter()
            .map(|a| a.id)
            .collect::<Vec<_>>();
        let single = TickRequest::Actions {
            ids: ids.into_iter().map(Num).collect(),
        };
        assert_eq!(f.state.plan_tick(plan, single, false).unwrap(), 1);
        assert_eq!(ticked(), [(ChangeKind::New, 1), (ChangeKind::Extra, 1)]);
    }

    #[test]
    fn a_discarded_plan_can_no_longer_be_ticked() {
        let f = fixture(&[("a", "1")], &[]);
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        f.state.plan_discard(plan).unwrap();
        let all = TickRequest::Matching {
            filter: ActionFilterView::default(),
        };
        let error = f.state.plan_tick(plan, all, true).unwrap_err();
        assert_eq!(error.kind, ErrorKind::PlanChanged);
        assert_eq!(f.state.plan_get(99).unwrap_err().kind, ErrorKind::NotFound);
    }

    #[test]
    fn a_plan_whose_location_was_removed_still_opens() {
        let f = fixture(&[("a", "1")], &[]);
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        f.state.catalog.remove_location("src").unwrap();
        let sides = f.state.plan_get(plan).unwrap().header.sides;
        assert_eq!((sides[0].removed, sides[1].removed), (true, false));
        assert_eq!(sides[0].label, "src");
        assert_eq!(f.shown(plan, ActionFilterView::default()).len(), 1);
    }

    #[test]
    fn a_new_backup_is_first_time() {
        let f = fixture(&[("a", "1")], &[]);
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        let views = f.state.plan_backups(plan).unwrap();
        let [source, backup] = views.as_slice() else {
            panic!("two sides, not {views:?}");
        };
        assert_eq!((source.side, &source.state), (0, &BackupState::Ready));
        assert_eq!(source.free_bytes, None);
        // A temporary folder may have a device identity, which confirms the place by itself.
        let location = f.state.catalog.location("bak").unwrap();
        let expected = if needs_confirmation(&location) {
            BackupState::FirstTime
        } else {
            BackupState::Ready
        };
        assert_eq!((backup.side, &backup.state), (1, &expected));
        assert!(backup.root.as_ref().is_some_and(|r| r.ends_with("bak")));
        assert_eq!(backup.free_bytes.is_some(), cfg!(unix));
    }

    #[test]
    fn a_missing_root_is_not_here() {
        let f = fixture(&[("a", "1")], &[]);
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        fs::remove_dir_all(f.dir.path().join("bak")).unwrap();
        let views = f.state.plan_backups(plan).unwrap();
        let status = LocationStatus::Missing;
        assert_eq!(views[1].state, BackupState::NotHere { status });
        assert_eq!((&views[1].root, views[1].free_bytes), (&None, None));
    }

    #[test]
    fn a_removed_location_is_removed() {
        let f = fixture(&[("a", "1")], &[]);
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        f.state.catalog.remove_location("bak").unwrap();
        let views = f.state.plan_backups(plan).unwrap();
        assert_eq!(views[1].state, BackupState::Removed);
        assert_eq!(views[0].state, BackupState::Ready);
    }
}
