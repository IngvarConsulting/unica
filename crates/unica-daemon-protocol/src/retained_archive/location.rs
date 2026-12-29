use std::env;
use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};
use unica_workspace::paths::{
    host_directory_child_names_equal, host_filesystem_case_sensitive, normalize_path_identity,
    path_starts_with_host_root,
};
use unica_workspace::state_fs::{self, HistoryNamespaceFence, StateDirectory};

fn unsafe_location() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "unsafe retained history location",
    )
}

pub(super) fn vault(provider: &StateDirectory, create: bool) -> io::Result<StateDirectory> {
    let home = ["HOME", "USERPROFILE"]
        .iter()
        .find_map(|key| env::var_os(key).filter(|value| !value.is_empty()))
        .ok_or_else(unsafe_location)?;
    under(
        provider,
        &PathBuf::from(home).join(".unica/retained-history-v5"),
        create,
    )
}

pub(super) fn under(
    provider: &StateDirectory,
    vault_parent: &Path,
    create: bool,
) -> io::Result<StateDirectory> {
    let caches = [
        env::var_os("UNICA_ARTIFACT_CACHE").map(PathBuf::from),
        unica_bootstrap::runtime_cache_root().ok(),
    ];
    let excluded: Vec<_> = std::iter::once(provider.path())
        .chain(caches.iter().flatten().map(PathBuf::as_path))
        .collect();
    open_vault(provider, vault_parent, &excluded, create)
}

fn open_vault(
    provider: &StateDirectory,
    vault_parent: &Path,
    excluded: &[&Path],
    create: bool,
) -> io::Result<StateDirectory> {
    if !vault_parent.is_absolute()
        || vault_parent
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(unsafe_location());
    }
    provider.validate_named_identity()?;
    let base = vault_parent.parent().ok_or_else(unsafe_location)?;
    let name = vault_parent.file_name().ok_or_else(unsafe_location)?;
    let before = check_boundaries(vault_parent, excluded)?;
    let fence = state_fs::history_namespace_fence()?;
    // Only the product's .unica directory may be missing above the archive.
    // The home and any caller-supplied test parent must already exist.
    let base = if base.file_name() == Some(OsStr::new(".unica")) {
        let home = StateDirectory::open(base.parent().ok_or_else(unsafe_location)?)?;
        // The old direct frontend creates ~/.unica under the user's umask.
        // It can be traversable while only its owner can replace child names.
        let base = open_child(&home, OsStr::new(".unica"), create)?;
        if fence == HistoryNamespaceFence::ExchangeNames {
            state_fs::verify_directory_file_exchange_parent(&base)?;
        }
        base
    } else {
        StateDirectory::open(base)?
    };
    if create && fence == HistoryNamespaceFence::InPlaceAcl {
        state_fs::verify_in_place_history_parent(&base)?;
    }
    let root = private_child(&base, name, create)?;
    if !create && fence == HistoryNamespaceFence::InPlaceAcl {
        state_fs::verify_in_place_history_parent(&base)?;
    }
    let id = u128::from_be_bytes(provider.identity().stable_bytes());
    let bound = private_child(&root, OsStr::new(&format!("{id:032x}")), create)?;
    for observed in &before {
        observed.validate()?;
    }
    if create {
        // Missing cache paths and aliases may now resolve to existing names.
        check_boundaries(vault_parent, excluded)?;
    }
    provider.validate_named_identity()?;
    bound.validate_named_identity()?;
    Ok(bound)
}

fn private_child(
    parent: &StateDirectory,
    name: &OsStr,
    create: bool,
) -> io::Result<StateDirectory> {
    let child = open_child(parent, name, create)?;
    child.verify_owner_only()?;
    Ok(child)
}

fn open_child(parent: &StateDirectory, name: &OsStr, create: bool) -> io::Result<StateDirectory> {
    let child = match parent.retain_directory_child(name) {
        Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
            match state_fs::create_history_directory(parent, name) {
                Ok(child) => Ok(child),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    parent.retain_directory_child(name)
                }
                Err(error) => Err(error),
            }
        }
        result => result,
    }?;
    if create {
        super::sync_publication_parent(parent)?;
        child.validate_named_identity()?;
    }
    Ok(child)
}

struct Boundary {
    path: PathBuf,
    ancestors: Vec<StateDirectory>,
}

impl Boundary {
    fn observe(path: &Path) -> io::Result<Self> {
        let path = normalize_path_identity(path).map_err(io::Error::other)?;
        let mut ancestors = Vec::new();
        for ancestor in path.ancestors() {
            match StateDirectory::open(ancestor) {
                Ok(directory) => ancestors.push(directory),
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            }
        }
        if ancestors.is_empty() {
            return Err(unsafe_location());
        }
        Ok(Self { path, ancestors })
    }

    fn overlaps(&self, other: &Self) -> io::Result<bool> {
        if path_starts_with_host_root(&self.path, &other.path)
            || path_starts_with_host_root(&other.path, &self.path)
        {
            return Ok(true);
        }
        // Two different canonical names can still descend from the same
        // physical directory, e.g. through a bind mount.
        for left in &self.ancestors {
            for right in &other.ancestors {
                if left.identity() == right.identity() {
                    let left_tail = self
                        .path
                        .strip_prefix(left.path())
                        .map_err(io::Error::other)?;
                    let right_tail = other
                        .path
                        .strip_prefix(right.path())
                        .map_err(io::Error::other)?;
                    if tails_overlap(left.path(), left_tail, right_tail)? {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    fn validate(&self) -> io::Result<()> {
        for directory in &self.ancestors {
            directory.validate_named_identity()?;
        }
        Ok(())
    }
}

fn tails_overlap(anchor: &Path, left: &Path, right: &Path) -> io::Result<bool> {
    let mut parent = anchor.to_owned();
    for (left, right) in left.iter().zip(right.iter()) {
        if left != right {
            let left_bytes = left.as_encoded_bytes();
            let right_bytes = right.as_encoded_bytes();
            let ascii = left_bytes.is_ascii() && right_bytes.is_ascii();
            if ascii && !left_bytes.eq_ignore_ascii_case(right_bytes) {
                return Ok(false);
            }
            let case_sensitive = match host_filesystem_case_sensitive(&parent) {
                Ok(sensitive) => sensitive,
                // Neither descendant exists: allow for case-insensitive
                // lookup when the future directory is created.
                Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                Err(error) if ascii && error.kind() == io::ErrorKind::Unsupported => false,
                Err(error) => return Err(error),
            };
            if !host_directory_child_names_equal(&parent, left, right, case_sensitive)? {
                return Ok(false);
            }
        }
        parent.push(left);
    }
    Ok(true)
}

fn check_boundaries(path: &Path, excluded: &[&Path]) -> io::Result<Vec<Boundary>> {
    let vault = Boundary::observe(path)?;
    let mut observed = Vec::new();
    for excluded in excluded {
        let other = Boundary::observe(excluded)?;
        if vault.overlaps(&other)? {
            return Err(unsafe_location());
        }
        observed.push(other);
    }
    observed.push(vault);
    Ok(observed)
}

#[cfg(test)]
#[path = "../../tests/platform/retained_archive_location.rs"]
mod tests;
