mod bare_storage;
pub mod connections;
mod git;
mod operation_file;
mod repository_clone;
mod repository_import;
pub use repository_clone::ImportResult;
pub use repository_import::{Discovery, ImportCandidate, ImportReview, ImportRow, ImportSelection};
mod state;
mod storage;
mod workspace;
mod workspace_add;
mod workspace_pull_requests;
mod workspace_status;
pub use workspace_add::{
    BranchSource, PointerCheckout, WorktreeAddOperation, WorktreeAddOutcome, WorktreeAddReview,
    WorktreeAddSummary,
};
pub use workspace_pull_requests::{PullRequestObservation, WorkspacePullRequests};

pub use bare_storage::{BareStorageReview, BareStorageStatus};
pub use repository_clone::{
    CloneAbandonDetails, CloneAbandonReview, CloneOperation, CloneReview, CloneSourceKind,
    HttpsCloneOutcome,
};
pub use workspace::{
    FolderInspection, FolderReview, RepositoryListEntry, WorkspaceError, WorkspaceListEntry,
    WorkspaceMember, WorkspaceStore, WorkspaceSummary,
};
pub use workspace_status::{Row, RowStatus, WorkspaceStatus};
