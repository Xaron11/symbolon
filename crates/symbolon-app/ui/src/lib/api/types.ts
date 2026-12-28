// The shapes the backend sends and accepts. tauri-specta generates a `_Serialize` variant (what
// Rust sends: optional values always present, maybe null) and a `_Deserialize` variant (what
// Rust accepts: optional values may be left out) for types with optional fields; screens use
// these names instead.
import type * as B from './bindings';

/** A saved location as the Locations screen shows it. */
export type LocationView = B.LocationView_Serialize;
/** Whether a location can be reached now. */
export type LocationStatus = B.LocationStatus;
/** Where a location's files live. */
export type LocationKind = B.LocationKind;
/** When a location's files are hashed. */
export type HashPolicy = B.HashPolicyView;
/** The Add location form. */
export type NewLocationRequest = B.NewLocationRequest_Deserialize;
/** What a location's catalog holds. */
export type StatsView = B.StatsView;
/** One recorded scan. */
export type ScanBrief = B.ScanBrief_Serialize;
/** A recorded scan of any location. */
export type RecentScanView = B.RecentScanView_Serialize;
/** A problem a scan recorded. */
export type WarningView = B.WarningView_Serialize;
/** A phone adb can see. */
export type DeviceView = B.DeviceView_Serialize;
/** One message about a running scan. */
export type ScanUpdate = B.ScanUpdate;
/** How a scan ended, or that it runs. */
export type ScanStatus = B.ScanStatusView;
/** A location's catalog changed under a browser. */
export type BrowseChange = B.BrowseChange;
/** An entry of a location's catalog. */
export type EntryView = B.EntryView_Serialize;
/** The comparison picker's choices. */
export type CompareRequest = B.CompareRequest_Deserialize;
/** One side of a comparison. */
export type SideRequest = B.SideRequest_Serialize;
/** An opened comparison. */
export type CompareOpened = B.CompareOpened_Serialize;
/** Which comparison rows to read; unset fields match everything. */
export type ApiFilter = B.ApiFilter_Deserialize;
/** A row order. */
export type RowOrder = B.RowOrderView;
/** A comparison category, named as core names it. */
export type CategoryName = B.CategoryName;
/** Totals by category. */
export type SummaryView = B.SummaryView;
/** Rows, entries and bytes of one category. */
export type CategoryTotals = B.CategoryTotals;
/** Rows, entries and bytes of the only-in rows held by exactly some sides. */
export type OnlyInTotals = B.OnlyInTotals;
/** A classified row. */
export type CompareRowView = B.CompareRowView_Serialize;
/** One side's entry in a row. */
export type CellView = B.CellView_Serialize;
/** A child in the comparison tree. */
export type TreeNodeView = B.TreeNodeView_Serialize;
/** Rows and bytes of one extension. */
export type ExtensionView = B.ExtensionView_Serialize;
/** Rows and bytes in one size bucket. */
export type SizeBucketView = B.SizeBucketView_Serialize;
/** Files with the same content within one side. */
export type DuplicateSetView = B.DuplicateSetView_Serialize;
/** Duplicate totals of one side. */
export type DuplicateTotalsView = B.DuplicateTotalsView;
/** Background verification of a comparison. */
export type VerifyUpdate = B.VerifyUpdate;
/** What a side of a plan is for. */
export type Role = B.RoleView;
/** Where a plan is in its life. */
export type PlanStatus = B.PlanStatusView;
/** What a change does to the backup. */
export type ChangeKind = B.ChangeKind;
/** How far a change got. */
export type ActionStatus = B.ActionStatusView;
/** Why a change needs a look, or what the problem is. */
export type NoteView = B.NoteView;
/** One side of a plan. */
export type PlanSideView = B.PlanSideView;
/** A plan as a list shows it. */
export type PlanHeaderView = B.PlanHeaderView_Serialize;
/** A plan with its totals. */
export type PlanView = B.PlanView_Serialize;
/** Where a side of a plan is now, and how much room it has. */
export type BackupView = B.BackupView_Serialize;
/** The changes of one kind on one backup. */
export type GroupView = B.GroupView;
/** One change of a plan. */
export type ActionView = B.ActionView_Serialize;
/** Which changes to show; unset fields match everything. */
export type ActionFilter = B.ActionFilterView_Deserialize;
/** The changes to tick or untick. */
export type TickRequest = B.TickRequest_Deserialize;
/** Which rows of a comparison to plan. */
export type PlanRowsRequest = B.PlanRowsRequest_Deserialize;
/** The Make a plan dialog. */
export type NewPlanRequest = B.NewPlanRequest_Deserialize;
/** Whether a plan is applied or undone. */
export type RunMode = B.RunMode;
/** What is left to apply or undo. */
export type PlanLeft = B.PlanLeft;
/** One message about a running plan. */
export type PlanUpdate = B.PlanUpdate;
/** The quarantined files of one run. */
export type QuarantineRunView = B.QuarantineRunView;
/** A file that a run moved to quarantine. */
export type QuarantinedFileView = B.QuarantinedFileView_Serialize;
/** What restoring or deleting quarantined files did. */
export type QuarantineResult = B.QuarantineResult;
/** What went wrong in a command. */
export type ErrorKind = B.ErrorKind;
