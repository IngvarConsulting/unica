//! Версионированные связи объявлений BSL с перехватами и подписками.
use super::*;

pub(super) const KIND: KindDeclaration = KindDeclaration {
    named: false,
    ..KindDeclaration::new("Relations")
};
