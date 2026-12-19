/// Заимствование объекта расширением, как его пишет платформа.
///
/// `extends` — `ExtendedConfigurationObject`, UUID объекта родителя как есть.
/// `overrides` — список свойств из `xr:PropertyState`, а не флаг: платформа
/// перечисляет перекрытые свойства поимённо, и заимствованный объект без
/// перекрытий `PropertyState` не несёт вовсе.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MetaBorrowing {
    /// Явная принадлежность, когда её можно определить по ObjectBelonging.
    /// У корня расширения Adopted не указывает на заимствование.
    pub object_belonging: Option<String>,
    pub extends: Option<String>,
    pub overrides: Vec<String>,
}

impl MetaBorrowing {
    pub fn is_borrowed(&self) -> bool {
        match self.object_belonging.as_deref() {
            Some(value) => value == "Adopted",
            None => self.extends.is_some(),
        }
    }
}
