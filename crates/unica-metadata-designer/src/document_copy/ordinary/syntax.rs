//! Lossless brace notation. Atom ranges include quotes; quoted text and binary
//! literals cannot be mistaken for an unquoted identity.
use std::ops::Range;

// resource-limit: document-copy.ordinary-form-depth
// class: format
// unit: depth
// scope: record
// value: 128
// resource: Глубина рекурсивного разбора записи обычной формы.
// status: unproven
// origin: #3164
// problem: Глубокая запись может исчерпать стек при разборе.
// on-reach: предпросмотр отказывает до записи из-за глубины формы
const MAX_RECORD_DEPTH: usize = 128;

pub(super) enum Value<'a> {
    Atom { raw: &'a str, start: usize },
    List(Vec<Value<'a>>),
}

impl<'a> Value<'a> {
    pub(super) fn raw(&self) -> Option<&'a str> {
        match self {
            Self::Atom { raw, .. } => Some(raw),
            _ => None,
        }
    }
    pub(super) fn range(&self) -> Option<Range<usize>> {
        match self {
            Self::Atom { raw, start } => Some(*start..*start + raw.len()),
            _ => None,
        }
    }
    pub(super) fn list(&self) -> Result<&[Value<'a>], &'static str> {
        match self {
            Self::List(v) => Ok(v),
            _ => Err("expected an ordinary form record"),
        }
    }
    pub(super) fn at(&self, path: &[usize]) -> Result<&Self, &'static str> {
        path.iter().try_fold(self, |node, index| {
            node.list()?
                .get(*index)
                .ok_or("incomplete ordinary form record")
        })
    }
    pub(super) fn number(&self) -> Result<usize, &'static str> {
        self.raw()
            .and_then(|s| s.parse().ok())
            .ok_or("invalid ordinary form count")
    }
    pub(super) fn visit(
        &self,
        f: &mut impl FnMut(&Self) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        f(self)?;
        if let Self::List(v) = self {
            for item in v {
                item.visit(f)?;
            }
        }
        Ok(())
    }
}

struct Parser<'a> {
    input: &'a str,
    offset: usize,
}

impl<'a> Parser<'a> {
    fn byte(&self) -> Option<u8> {
        self.input.as_bytes().get(self.offset).copied()
    }
    fn whitespace(&mut self) {
        while self.byte().is_some_and(|ch| ch.is_ascii_whitespace()) {
            self.offset += 1;
        }
    }
    fn value(&mut self, depth: usize) -> Result<Value<'a>, &'static str> {
        self.whitespace();
        let start = self.offset;
        match self.byte() {
            Some(b'{') => {
                if depth >= MAX_RECORD_DEPTH {
                    return Err("ordinary form nesting limit exceeded");
                }
                self.offset += 1;
                self.whitespace();
                let mut values = Vec::new();
                if self.byte() != Some(b'}') {
                    loop {
                        values.push(self.value(depth + 1)?);
                        self.whitespace();
                        match self.byte() {
                            Some(b',') => self.offset += 1,
                            Some(b'}') => break,
                            _ => return Err("invalid ordinary form record delimiter"),
                        }
                    }
                }
                self.offset += 1;
                Ok(Value::List(values))
            }
            Some(b'"') => {
                self.offset += 1;
                loop {
                    match self.byte() {
                        None => return Err("unterminated ordinary form string"),
                        Some(b'"') => {
                            self.offset += 1;
                            if self.byte() != Some(b'"') {
                                break;
                            }
                            self.offset += 1;
                        }
                        _ => self.offset += 1,
                    }
                }
                Ok(Value::Atom {
                    raw: &self.input[start..self.offset],
                    start,
                })
            }
            Some(b',' | b'}') | None => Err("missing ordinary form value"),
            _ => {
                while self
                    .byte()
                    .is_some_and(|c| !matches!(c, b',' | b'}' | b'{' | b'"'))
                {
                    self.offset += 1;
                }
                let raw = self.input[start..self.offset]
                    .trim_end_matches(|c: char| c.is_ascii_whitespace());
                if raw.is_empty() {
                    return Err("empty ordinary form atom");
                }
                Ok(Value::Atom { raw, start })
            }
        }
    }
}

pub(super) fn parse(text: &str) -> Result<Value<'_>, &'static str> {
    let offset = text
        .strip_prefix('\u{feff}')
        .map_or(0, |_| '\u{feff}'.len_utf8());
    let mut parser = Parser {
        input: text,
        offset,
    };
    let value = parser.value(0)?;
    parser.whitespace();
    if parser.byte().is_some() {
        return Err("trailing ordinary form data");
    }
    Ok(value)
}
