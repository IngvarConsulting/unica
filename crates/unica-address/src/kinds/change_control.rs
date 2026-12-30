//! Versioned three-way comparison for a controlled extension method.
use super::*;
pub(super) const KIND: KindDeclaration = KindDeclaration {
    named: false,
    ..KindDeclaration::new("ChangeControl")
};
