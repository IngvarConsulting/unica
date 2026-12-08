use super::ApplyAdmission;
use crate::apply::ApplyStagedState;
use crate::platform::filesystem::stable_path_identity_bytes;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use unica_source_contract::proposal::{
    ApplyPlanError, ApplyPlanErrorKind, ApplyStagingError, ApplyStagingErrorKind,
};
use unica_source_contract::SourceSetKind;
use uuid::Uuid;

const LEGACY_RECORD_PREFIX: &[u8] = b"unica-extension-baseline-v1\0";
const RECORD_PREFIX: &[u8; LEGACY_RECORD_PREFIX.len()] = b"unica-extension-baseline-v2\0";
// resource-limit-excluded: точный размер записи из префикса и 32 байтов SHA-256
const RECORD_BYTES: usize = RECORD_PREFIX.len() + 32;

/// The comparison used by a confirmed extension baseline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtensionBaselineVersion {
    V1,
    V2,
}

impl ExtensionBaselineVersion {
    fn record_prefix(self) -> &'static [u8] {
        match self {
            Self::V1 => LEGACY_RECORD_PREFIX,
            Self::V2 => RECORD_PREFIX,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtensionBaselineStamp {
    pub version: ExtensionBaselineVersion,
    pub digest: [u8; 32],
}

pub(super) struct ExtensionBaseline {
    uuid: Uuid,
    relative: PathBuf,
    preimage: Option<Vec<u8>>,
    published_stamp: Option<ExtensionBaselineStamp>,
}

impl ExtensionBaseline {
    pub(super) fn fingerprint(&self, hash: &mut Sha256) {
        hash.update(b"unica-extension-baseline-observation-v1\0");
        hash.update(self.uuid.as_bytes());
        match &self.preimage {
            Some(bytes) => {
                hash.update([1]);
                hash.update((bytes.len() as u64).to_be_bytes());
                hash.update(bytes);
            }
            None => hash.update([0]),
        }
        match self.published_stamp {
            Some(stamp) => {
                hash.update([1]);
                hash.update(stamp.version.record_prefix());
                hash.update(stamp.digest);
            }
            None => hash.update([0]),
        }
    }

    pub(super) fn stage(
        &self,
        cache: &mut ApplyStagedState,
        source_changed: bool,
    ) -> Result<(), ApplyStagingError> {
        let observed = cache.read_bounded(&self.relative, RECORD_BYTES)?;
        if observed != self.preimage {
            return Err(ApplyStagingError::new(
                ApplyStagingErrorKind::ConcurrentRevision,
                "the confirmed extension baseline changed during planning",
            ));
        }
        let Some(stamp) = self.published_stamp.filter(|_| source_changed) else {
            return Ok(());
        };
        let mut bytes = stamp.version.record_prefix().to_vec();
        bytes.extend_from_slice(&stamp.digest);
        if let Some(preimage) = &self.preimage {
            cache.replace(&self.relative, preimage, bytes)
        } else {
            cache.create(&self.relative, bytes)
        }
    }

    fn read_stamp(&self) -> Result<Option<ExtensionBaselineStamp>, ApplyPlanError> {
        self.preimage
            .as_deref()
            .map(|bytes| {
                let (version, digest) = if let Some(digest) = bytes.strip_prefix(RECORD_PREFIX) {
                    (ExtensionBaselineVersion::V2, digest)
                } else if let Some(digest) = bytes.strip_prefix(LEGACY_RECORD_PREFIX) {
                    (ExtensionBaselineVersion::V1, digest)
                } else {
                    return Err(invalid_record());
                };
                Ok(ExtensionBaselineStamp {
                    version,
                    digest: digest.try_into().map_err(|_| invalid_record())?,
                })
            })
            .transpose()
    }
}

fn invalid_record() -> ApplyPlanError {
    ApplyPlanError::new(
        ApplyPlanErrorKind::InvalidState,
        "the recorded extension baseline is unreadable; provide the installed CFE as baseline",
    )
}

impl ApplyAdmission {
    pub(super) fn workspace_cache_state(&self) -> ApplyStagedState {
        ApplyStagedState::from_retained_root(
            Arc::clone(&self.workspace_cache.anchor),
            self.deadline,
            self.cancellation.clone(),
            self.writer_authority.clone(),
        )
    }

    /// Returns the baseline previously published for this exact extension.
    /// The existing cache image also becomes an input of the retained plan.
    pub fn read_extension_baseline(
        &mut self,
        uuid: Uuid,
    ) -> Result<Option<ExtensionBaselineStamp>, ApplyPlanError> {
        self.observe_extension_baseline(uuid)?.read_stamp()
    }

    /// Stages the next baseline in the cache participant of the source transaction.
    pub fn set_extension_baseline(
        &mut self,
        uuid: Uuid,
        stamp: ExtensionBaselineStamp,
    ) -> Result<(), ApplyPlanError> {
        self.observe_extension_baseline(uuid)?.published_stamp = Some(stamp);
        Ok(())
    }

    fn observe_extension_baseline(
        &mut self,
        uuid: Uuid,
    ) -> Result<&mut ExtensionBaseline, ApplyPlanError> {
        if self.source_set.kind != SourceSetKind::Extension
            || self
                .extension_baseline
                .as_ref()
                .is_some_and(|baseline| baseline.uuid != uuid)
        {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidState,
                "an apply plan may keep a baseline for only its selected extension",
            ));
        }
        if self.extension_baseline.is_none() {
            let root = stable_path_identity_bytes(&self.actor_identity.workspace_root)
                .map_err(|error| ApplyPlanError::new(ApplyPlanErrorKind::InvalidState, error))?;
            let mut hash = Sha256::new();
            hash.update(b"unica-extension-baseline-key-v1\0");
            hash.update((root.len() as u64).to_be_bytes());
            hash.update(&root);
            let name = self.source_set.name.as_bytes();
            hash.update((name.len() as u64).to_be_bytes());
            hash.update(name);
            hash.update(self.source_root.identity().stable_bytes());
            hash.update(uuid.as_bytes());
            let relative = self
                .workspace_cache
                .relative_root
                .join("extension-source-baselines")
                .join(format!("{:x}.baseline", hash.finalize()));
            let preimage = self
                .workspace_cache_state()
                .read_bounded(&relative, RECORD_BYTES)
                .map_err(|error| ApplyPlanError::staging(error, self.source_set.name.clone()))?;
            self.extension_baseline = Some(ExtensionBaseline {
                uuid,
                relative,
                preimage,
                published_stamp: None,
            });
        }
        Ok(self
            .extension_baseline
            .as_mut()
            .expect("extension baseline observation was created"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::{
        apply_writer_authority_for_test, workspace_cache_participant_authority_for_test,
    };
    use crate::platform::filesystem::RetainedDirectoryCapability;
    use crate::test_support::canonical_path;
    use std::fs;
    use std::path::Path;
    use unica_work_control::cancellation::CancellationToken;
    use unica_work_control::provider_deadline::ProviderDeadline;

    /// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
    #[test]
    fn extension_baseline_rolls_back_with_the_published_extension_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = canonical_path(temp.path());
        let source = root.join("source");
        let cache = root.join("cache");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&cache).unwrap();
        let descriptor = Path::new("Ext/Module.bsl");
        fs::create_dir(source.join("Ext")).unwrap();
        fs::write(source.join(descriptor), b"old").unwrap();
        let record = PathBuf::from("extension.baseline");
        let old_stamp = ExtensionBaselineStamp {
            version: ExtensionBaselineVersion::V1,
            digest: [1; 32],
        };
        let next_stamp = ExtensionBaselineStamp {
            version: ExtensionBaselineVersion::V2,
            digest: [2; 32],
        };
        let old_record = [LEGACY_RECORD_PREFIX, &old_stamp.digest].concat();
        fs::write(cache.join(&record), &old_record).unwrap();
        let baseline = ExtensionBaseline {
            uuid: Uuid::nil(),
            relative: record.clone(),
            preimage: Some(old_record.clone()),
            published_stamp: Some(next_stamp),
        };
        assert_eq!(baseline.read_stamp().unwrap(), Some(old_stamp));
        let authority = apply_writer_authority_for_test();
        let cache_root = RetainedDirectoryCapability::open(&cache).unwrap();
        let cache_participant =
            workspace_cache_participant_authority_for_test(authority.clone(), &cache_root);
        let staged = |root| {
            ApplyStagedState::from_retained_root(
                Arc::new(root),
                ProviderDeadline::no_deadline(),
                CancellationToken::new(),
                authority.clone(),
            )
        };
        let mut no_changes = staged(cache_root.clone());
        baseline.stage(&mut no_changes, false).unwrap();
        assert!(no_changes.planned_changes().is_empty());

        let transaction = || {
            let mut source_state = staged(RetainedDirectoryCapability::open(&source).unwrap());
            source_state
                .replace(descriptor, b"old", b"new".to_vec())
                .unwrap();
            let mut cache_state = staged(cache_root.clone());
            baseline.stage(&mut cache_state, true).unwrap();
            source_state
                .finalize()
                .unwrap()
                .close_with_workspace_cache_participant(
                    cache_state.finalize().unwrap(),
                    &cache_participant,
                )
                .unwrap()
        };
        let new_record = [RECORD_PREFIX.as_slice(), &next_stamp.digest].concat();
        assert!(transaction()
            .commit_retained_apply_with(
                authority.clone(),
                || Ok(()),
                || {
                    assert_eq!(fs::read(source.join(descriptor)).unwrap(), b"new");
                    assert_eq!(fs::read(cache.join(&record)).unwrap(), new_record);
                    Err::<(), _>("injected post-publication refusal".to_owned())
                },
            )
            .is_err());
        assert_eq!(fs::read(source.join(descriptor)).unwrap(), b"old");
        assert_eq!(fs::read(cache.join(&record)).unwrap(), old_record);
        transaction()
            .commit_retained_apply_with(authority.clone(), || Ok(()), || Ok(()))
            .unwrap();
        assert_eq!(fs::read(source.join(descriptor)).unwrap(), b"new");
        assert_eq!(fs::read(cache.join(&record)).unwrap(), new_record);
    }
}
