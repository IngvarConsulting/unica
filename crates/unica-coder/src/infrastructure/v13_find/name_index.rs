//! Normalized keys share the lifetime of their descriptor. A complete
//! observed walk can also retain qualified addresses and file observations
//! until the source catalog is replaced or evicted.
use super::{
    find_checkpoint, path_text, CancellationToken, DescriptorNames, FindBuildError,
    ProviderDeadline,
};
use crate::application::v13::find::{IndexedName, NameKeys};
use std::path::Path;

impl DescriptorNames {
    pub(super) fn prepare_index(
        &mut self,
        relative: &Path,
        stem: &str,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<(), FindBuildError> {
        let mut index = NameKeys::new(path_text(relative), stem, self.synonym.as_deref());
        for field in &self.fields {
            find_checkpoint(deadline, cancellation)?;
            index.push_field(&field.name);
        }
        index.compact();
        self.index = Some(Box::new(index));
        Ok(())
    }

    pub(super) fn indexed_owner(&self) -> Option<IndexedName<'_>> {
        Some(
            self.index
                .as_ref()?
                .owner(self.name.as_deref()?, self.synonym.as_deref()),
        )
    }

    pub(super) fn indexed_field(&self, ordinal: usize) -> Option<IndexedName<'_>> {
        self.index
            .as_ref()?
            .field(ordinal, &self.fields.get(ordinal)?.name)
    }
}
