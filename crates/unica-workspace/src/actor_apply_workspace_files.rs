use super::{
    apply_publication_checkpoint, apply_staging_checkpoint, ApplyPublicationError,
    ApplyPublicationErrorKind,
};
use crate::platform::filesystem::{
    file_stamp, stable_path_identity_bytes, RetainedDirectoryCapability,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use unica_source_contract::proposal::{
    ApplyPlanError, ApplyPlanErrorKind, ApplyStagingError, ApplyStagingErrorKind,
};
use unica_source_contract::read::FileStamp;
use unica_work_control::cancellation::CancellationToken;
use unica_work_control::provider_deadline::ProviderDeadline;

/// Inputs read outside the declared source sets. The project source-selection
/// evidence supplies their retained workspace root at all publication gates.
#[derive(Default)]
pub(crate) struct ApplyWorkspaceFiles(BTreeMap<PathBuf, FileRead>);

struct FileRead {
    limit: usize,
    image: Option<FileImage>,
}

#[derive(PartialEq, Eq)]
struct FileImage {
    stamp: FileStamp,
    sha256: [u8; 32],
}

impl ApplyWorkspaceFiles {
    pub(crate) fn read(
        &mut self,
        root: &RetainedDirectoryCapability,
        relative: &Path,
        limit: usize,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<Option<Vec<u8>>, ApplyPlanError> {
        let mut bytes = Vec::new();
        let mut stopped = None;
        let image = read_file(root, relative, limit, &mut bytes, || {
            apply_staging_checkpoint(deadline, cancellation, "apply workspace input read").map_err(
                |error| {
                    stopped = Some(error);
                    io::Error::other("apply workspace input read stopped")
                },
            )
        });
        if let Some(error) = stopped {
            return Err(ApplyPlanError::staging(error, "ops[0].args.values.input"));
        }
        let image = image.map_err(|_| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidSource,
                "could not read an unchanged regular workspace input",
            )
        })?;
        if self
            .0
            .get(relative)
            .is_some_and(|previous| previous.image != image)
        {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidSource,
                "workspace input changed while preparing apply",
            ));
        }
        let output = image.as_ref().map(|_| bytes);
        self.0
            .insert(relative.to_owned(), FileRead { limit, image });
        Ok(output)
    }

    pub(crate) fn fingerprint(&self, hash: &mut Sha256) -> Result<(), ApplyStagingError> {
        if self.0.is_empty() {
            return Ok(());
        }
        hash.update(b"unica-apply-workspace-inputs\0");
        hash.update((self.0.len() as u64).to_be_bytes());
        for (relative, read) in &self.0 {
            let path = stable_path_identity_bytes(relative).map_err(|error| {
                ApplyStagingError::new(ApplyStagingErrorKind::UnsupportedProvider, error)
            })?;
            hash.update((path.len() as u64).to_be_bytes());
            hash.update(path);
            if let Some(image) = &read.image {
                hash.update([1]);
                hash.update(image.sha256);
            } else {
                hash.update([0]);
            }
        }
        Ok(())
    }

    pub(crate) fn confirm(
        &self,
        root: &RetainedDirectoryCapability,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<(), ApplyPublicationError> {
        for (relative, expected) in &self.0 {
            let mut stopped = None;
            let image = read_file(root, relative, expected.limit, &mut io::sink(), || {
                apply_publication_checkpoint(
                    deadline,
                    cancellation,
                    "apply workspace input confirmation",
                )
                .map_err(|error| {
                    stopped = Some(error);
                    io::Error::other("apply workspace input confirmation stopped")
                })
            });
            if let Some(error) = stopped {
                return Err(error);
            }
            if !image.is_ok_and(|image| image == expected.image) {
                return Err(ApplyPublicationError::new(
                    ApplyPublicationErrorKind::ConcurrentRevision,
                    "a workspace input used to prepare apply changed",
                ));
            }
        }
        Ok(())
    }
}

fn read_file(
    root: &RetainedDirectoryCapability,
    relative: &Path,
    limit: usize,
    output: &mut impl io::Write,
    mut checkpoint: impl FnMut() -> io::Result<()>,
) -> io::Result<Option<FileImage>> {
    checkpoint()?;
    root.validate_named_identity()?;
    let file = match root.open_relative_regular_nofollow(relative) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            root.validate_named_identity()?;
            checkpoint()?;
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let stamp = file_stamp(&file)?;
    let mut bounded = file.take((limit as u64).saturating_add(1));
    let mut hash = Sha256::new();
    let mut count = 0_usize;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        checkpoint()?;
        let size = match bounded.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if size == 0 {
            break;
        }
        count += size;
        if count > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "workspace input exceeds its read limit",
            ));
        }
        output.write_all(&buffer[..size])?;
        hash.update(&buffer[..size]);
    }
    if file_stamp(bounded.get_ref())? != stamp || root.relative_file_stamp(relative)? != Some(stamp)
    {
        return Err(io::Error::other("workspace input changed while reading"));
    }
    root.validate_named_identity()?;
    checkpoint()?;
    Ok(Some(FileImage {
        stamp,
        sha256: hash.finalize().into(),
    }))
}
