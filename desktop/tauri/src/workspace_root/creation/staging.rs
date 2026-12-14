use std::{ffi::OsStr, path::Path};

#[cfg(windows)]
use super::unconfirmed;
use super::{
    NamedWorkspaceError, OpenDirectory, child_exists, creation_error, destination_exists,
    registry_io, verify_root,
};

#[cfg(windows)]
pub(super) fn create_folder(
    data: &OpenDirectory,
    root: &OpenDirectory,
    name: &OsStr,
    _id: &str,
    before_destination: impl FnOnce(&Path),
) -> Result<OpenDirectory, NamedWorkspaceError> {
    let destination = root.path.join(name);
    before_destination(&destination);
    data.verify_location().map_err(registry_io)?;
    verify_root(root)?;
    match root.create_child_handle(name) {
        Ok(handle) => {
            verify_root(root).map_err(|error| unconfirmed(&destination, error))?;
            OpenDirectory::from_created_handle(handle)
                .map_err(|error| unconfirmed(&destination, creation_error(error)))
        }
        Err(error) => Err(destination_error(root, name, error).into()),
    }
}

#[cfg(unix)]
pub(super) fn create_folder(
    data: &OpenDirectory,
    root: &OpenDirectory,
    name: &OsStr,
    id: &str,
    before_destination: impl FnOnce(&Path),
) -> Result<OpenDirectory, NamedWorkspaceError> {
    use crate::{WorkspaceError, storage::publication::publish_private_child};
    use rustix::fs::Mode;

    let parent = if root.owner_controls_names().is_ok_and(|controls| controls) {
        root
    } else if data.identity.volume == root.identity.volume
        && data.owner_controls_names().map_err(registry_io)?
    {
        data
    } else {
        return Err(WorkspaceError::new(
            "workspace_creation_failed",
            "Choose a Workspace Root with a private staging location on the same filesystem.",
        )
        .into());
    };
    let namespace = format!(".bearforge-workspace-{id}");
    let namespace = OsStr::new(&namespace);
    let stage_path = parent.path.join(namespace);
    let stage_error = |error| NamedWorkspaceError::at(error, stage_path.clone());
    parent.verify_location().map_err(creation_error)?;
    parent
        .create_child_exclusive(namespace, Mode::from_bits_truncate(0o700))
        .map_err(creation_error)?;
    let container = parent
        .open_child(namespace)
        .map_err(|error| stage_error(creation_error(error)))?;
    let permissions_error = |error| stage_error(creation_error(error));
    if !parent.owner_controls_names().map_err(permissions_error)?
        || !container
            .has_owner_only_access()
            .map_err(permissions_error)?
    {
        return Err(stage_error(WorkspaceError::new(
            "workspace_creation_failed",
            "The staging location is no longer private. Verify its permissions before trying again.",
        )));
    }
    container
        .verify_location()
        .map_err(|error| stage_error(creation_error(error)))?;
    let staged_name = OsStr::new("workspace");
    container
        .create_child_exclusive(staged_name, Mode::from_bits_truncate(0o777))
        .map_err(|error| stage_error(creation_error(error)))?;
    let stage = container
        .open_child(staged_name)
        .map_err(|error| stage_error(creation_error(error)))?;

    before_destination(&root.path.join(name));
    data.verify_location()
        .map_err(|error| stage_error(registry_io(error)))?;
    verify_root(root).map_err(stage_error)?;
    if let Err(error) = publish_private_child(&container, staged_name, &stage, root, name) {
        let refusal = destination_error(root, name, error);
        if container
            .remove_owned_empty_child(staged_name, &stage)
            .is_ok()
            && parent
                .remove_owned_empty_child(namespace, &container)
                .is_ok()
        {
            return Err(refusal.into());
        }
        return Err(stage_error(refusal));
    }
    // The kernel will only remove an empty, still-owned namespace.
    let _ = parent.remove_owned_empty_child(namespace, &container);
    Ok(stage)
}

fn destination_error(
    root: &OpenDirectory,
    name: &OsStr,
    error: std::io::Error,
) -> super::WorkspaceError {
    match child_exists(root, name) {
        Ok(occupied) if occupied || error.kind() == std::io::ErrorKind::AlreadyExists => {
            destination_exists()
        }
        Ok(_) => creation_error(error),
        Err(root_error) => root_error,
    }
}
