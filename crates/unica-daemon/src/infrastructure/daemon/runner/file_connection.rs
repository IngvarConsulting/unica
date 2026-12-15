//! Read the same file identity the runner resolves without rebuilding its private arguments.

pub(super) fn declares_a_file_infobase(connection: &str) -> bool {
    let text = connection.trim();
    if text.starts_with(['/', '-']) {
        return raw_arguments(text).is_some_and(|args| args.iter().any(|arg| is_file_switch(arg)));
    }
    declared_directory(text, Selection::Profile).is_some()
}

fn is_file_switch(arg: &str) -> bool {
    arg.eq_ignore_ascii_case("/f") || arg.eq_ignore_ascii_case("-f")
}

/// The runner resolves the first File parameter or the argument following /F.
pub(crate) fn profile_directory(connection: &str) -> Option<String> {
    if connection.chars().any(char::is_control) {
        return None;
    }
    let text = connection.trim();
    if text.starts_with(['/', '-']) {
        let mut args = raw_arguments(text)?.into_iter();
        args.find(|arg| is_file_switch(arg))?;
        let value = args.next()?;
        // The runner's config loader trims /F and unwraps a pair of single quotes
        // after tokenization has already removed the double quotes.
        let value = value.trim();
        return Some(
            value
                .strip_prefix('\'')
                .and_then(|inner| inner.strip_suffix('\''))
                .unwrap_or(value)
                .to_owned(),
        );
    }
    declared_directory(text, Selection::Snapshot)
}

pub(crate) fn creation_directory(connection: &str) -> Option<String> {
    if connection.chars().any(char::is_control) {
        return None;
    }
    if connection.starts_with(['/', '-']) {
        raw_creation_directory(connection)
    } else {
        declared_directory(connection, Selection::Creation)
    }
}

#[derive(PartialEq)]
enum Selection {
    // The source-set route follows the runner's priority of File over Srvr/Ref.
    Profile,
    // Resolve the physical File value using the pinned runner's profile grammar.
    Snapshot,
    // The wizard observes and publishes one unambiguous target.
    Creation,
}

fn declared_directory(mut rest: &str, selection: Selection) -> Option<String> {
    let mut file = None;
    loop {
        rest = rest.trim_start_matches(|ch: char| ch == ';' || ch.is_whitespace());
        if rest.is_empty() {
            return file;
        }
        let (key, raw) = rest.split_once('=')?;
        let key = key.trim();
        if key.is_empty() || key.contains([';', '"', '\'']) {
            return None;
        }
        if selection == Selection::Creation
            && (key.eq_ignore_ascii_case("Srvr") || key.eq_ignore_ascii_case("Ref"))
        {
            return None;
        }
        let (value, quote, tail) = declared_value(raw.trim_start())?;
        if selection != Selection::Snapshot && quote.is_none() && value.contains('"') {
            return None;
        }
        if key.eq_ignore_ascii_case("File") {
            if selection == Selection::Creation && (file.is_some() || value.trim().is_empty()) {
                return None;
            }
            if file.is_none() && !value.trim().is_empty() {
                file = Some(match quote {
                    Some('"') => value.replace("\"\"", "\""),
                    Some('\'') => value.replace("''", "'"),
                    _ => value.to_owned(),
                });
            }
        }
        rest = tail;
    }
}

fn declared_value(raw: &str) -> Option<(&str, Option<char>, &str)> {
    let Some(quote @ ('"' | '\'')) = raw.chars().next() else {
        let (value, tail) = raw.split_once(';').unwrap_or((raw, ""));
        return Some((value.trim_end(), None, tail));
    };
    let mut marks = raw[1..].match_indices(quote).peekable();
    loop {
        let (index, _) = marks.next()?;
        if marks.next_if(|(next, _)| *next == index + 1).is_some() {
            continue;
        }
        let end = index + 1;
        let tail = raw[end + 1..].trim_start();
        let tail = if tail.is_empty() {
            tail
        } else {
            tail.strip_prefix(';')?
        };
        return Some((&raw[1..end], Some(quote), tail));
    }
}

fn raw_arguments(connection: &str) -> Option<Vec<String>> {
    let mut args = Vec::new();
    let mut part = String::new();
    let mut quoted = false;
    for ch in connection.chars() {
        if ch == '"' {
            quoted = !quoted;
        } else if ch.is_whitespace() && !quoted {
            if !part.is_empty() {
                args.push(std::mem::take(&mut part));
            }
        } else {
            part.push(ch);
        }
    }
    if !part.is_empty() {
        args.push(part);
    }
    (!quoted).then_some(args)
}

fn raw_creation_directory(connection: &str) -> Option<String> {
    let mut args = raw_arguments(connection)?.into_iter();
    let mut file = None;
    while let Some(arg) = args.next() {
        let key = arg.strip_prefix(['/', '-'])?.to_ascii_lowercase();
        match key.as_str() {
            "wa"
            | "wa+"
            | "wa-"
            | "disablestartupdialogs"
            | "disablestartupmessages"
            | "useprivilegedmode" => continue,
            "f" | "l" | "vl" | "o" | "n" | "p" | "uc" => {}
            _ if glued_platform_option(&key) => continue,
            _ => return None,
        }
        let value = args.next()?;
        // A Unix absolute path is also a valid /F argument.
        if value.trim().is_empty()
            || (value.trim_start().starts_with(['/', '-'])
                && !(key == "f" && std::path::Path::new(&value).is_absolute()))
        {
            return None;
        }
        if key == "f" && file.replace(value).is_some() {
            return None;
        }
    }
    file
}

// The platform accepts the session locale and connection speed attached to their switch.
fn glued_platform_option(key: &str) -> bool {
    if let Some(locale) = key.strip_prefix("vl") {
        let letters = |text: &str| text.len() == 2 && text.bytes().all(|b| b.is_ascii_alphabetic());
        return match locale.split_once(['_', '-']) {
            Some((language, region)) => {
                letters(language)
                    && (letters(region)
                        || (region.len() == 3 && region.bytes().all(|b| b.is_ascii_digit())))
            }
            None => letters(locale),
        };
    }
    matches!(
        key,
        "lar"
            | "laz"
            | "lbg"
            | "lde"
            | "lel"
            | "len"
            | "les"
            | "lfr"
            | "lhu"
            | "lhy"
            | "lit"
            | "lka"
            | "lkk"
            | "llt"
            | "llv"
            | "lpl"
            | "lpt_br"
            | "lro"
            | "lru"
            | "ltk"
            | "ltr"
            | "luk"
            | "lvi"
            | "lzh"
            | "onormal"
            | "olow"
    )
}
