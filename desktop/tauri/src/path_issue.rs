use std::{
    io,
    path::{Path, PathBuf},
};

use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PathAsset {
    Workspace,
    Storage,
    Bare,
    Checkout,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PathIssueKind {
    Missing,
    Replaced,
    Inaccessible,
    InvalidGit,
    IdentityUnverified,
    BranchChanged,
    StaleRegistration,
    RegistrationUnverified,
    StatusUnavailable,
    CheckoutOccupied,
}

impl PathIssueKind {
    pub(crate) fn from_directory_error(error: &io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::NotFound => Self::Missing,
            io::ErrorKind::InvalidInput | io::ErrorKind::NotADirectory => Self::Replaced,
            _ => Self::Inaccessible,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PathIssue {
    pub asset: PathAsset,
    pub kind: PathIssueKind,
    pub path: PathBuf,
    pub message: String,
}

impl PathIssue {
    pub(crate) fn new(
        asset: PathAsset,
        kind: PathIssueKind,
        path: &Path,
        message: impl Into<String>,
    ) -> Self {
        Self {
            asset,
            kind,
            path: path.to_path_buf(),
            message: message.into(),
        }
    }
}
