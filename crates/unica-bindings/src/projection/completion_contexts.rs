use super::{
    common_contexts, context_matches_symbol, directive_contexts, guard_result, role_contexts,
    CommonModuleProperties, LineIndex, ModuleRole, ParsedModule, PLATFORM_CONTEXTS,
};

type Platforms = u16;
const ALL: Platforms = (1 << PLATFORM_CONTEXTS.len()) - 1;

fn mask(matches: impl Fn(&str) -> bool) -> Platforms {
    PLATFORM_CONTEXTS
        .iter()
        .enumerate()
        .fold(0, |bits, (i, c)| bits | (Platforms::from(matches(c)) << i))
}

/// Possible platforms at one source location.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletionSite(Platforms);

impl CompletionSite {
    pub fn is_empty(&self) -> bool {
        self.0 == 0
    }
    pub fn platforms(&self) -> impl Iterator<Item = &'static str> {
        let allowed = self.0;
        PLATFORM_CONTEXTS
            .iter()
            .enumerate()
            .filter_map(move |(index, &name)| (allowed & (1 << index) != 0).then_some(name))
    }

    pub fn unrestricted() -> Self {
        Self(ALL)
    }

    pub fn restrict(&mut self, role: ModuleRole, common: Option<&CommonModuleProperties>) {
        let allowed = match (role, common) {
            (ModuleRole::Common, Some(properties)) => Some(common_contexts(properties, true)),
            _ => role_contexts(role, common),
        };
        if let Some(allowed) = allowed {
            self.0 &= mask(|c| allowed.iter().any(|a| a == c));
        }
    }

    pub fn may_reach_contexts(
        &self,
        matches: impl Fn(&str) -> bool,
        allow_client_to_server: bool,
    ) -> bool {
        self.may_call(&Self(mask(matches)), allow_client_to_server)
    }

    pub fn may_call(&self, declaration: &Self, allow_client_to_server: bool) -> bool {
        self.0 & declaration.0 != 0
            || (allow_client_to_server
                && self.0 & mask(|c| context_matches_symbol(c, "Client")) != 0
                && declaration.0 & mask(|c| c == "server") != 0)
    }
}

/// The effective context changes only at method and conditional branch boundaries.
pub struct CompletionContexts {
    starts: Vec<usize>,
    changes: Vec<(usize, CompletionSite)>,
    directives: Vec<(usize, CompletionSite)>,
}

impl CompletionContexts {
    pub fn new(parsed: &ParsedModule<'_>) -> Self {
        let lines = LineIndex::new(parsed.source_text());
        let platforms: Vec<_> = PLATFORM_CONTEXTS.iter().map(|s| s.to_string()).collect();
        let mut events = Vec::new();
        let restrict = |events: &mut Vec<_>, range: std::ops::Range<usize>, allowed: Platforms| {
            if allowed != ALL && !range.is_empty() {
                events.push((lines.line_of(range.start as u32), ALL ^ allowed, true));
                events.push((
                    lines.line_of((range.end - 1) as u32) + 1,
                    ALL ^ allowed,
                    false,
                ));
            }
        };
        for method in parsed.methods() {
            if let Some(directive) = method.annotations.iter().find(|a| a.is_compiler_directive) {
                let allowed = directive_contexts(Some(&directive.text), &platforms);
                restrict(
                    &mut events,
                    method.range,
                    mask(|c| allowed.iter().any(|a| a == c)),
                );
            }
        }
        let directives = changes_from_events(events.clone());
        for branch in parsed.conditional_branches() {
            restrict(
                &mut events,
                branch.range,
                mask(|c| {
                    let (matches, valid) = guard_result(&branch.guard, c);
                    matches.possible || !valid
                }),
            );
        }
        Self {
            starts: lines.starts,
            changes: changes_from_events(events),
            directives,
        }
    }

    pub fn at_offset(&self, byte_offset: usize) -> CompletionSite {
        self.at_line(self.starts.partition_point(|&start| start <= byte_offset))
    }

    /// One-based source line.
    pub fn at_line(&self, line: usize) -> CompletionSite {
        site_at_line(&self.changes, line)
    }

    /// In a statically dead branch the enclosing method still provides editing context.
    pub fn caller_at_offset(&self, byte_offset: usize) -> CompletionSite {
        let line = self.starts.partition_point(|&start| start <= byte_offset);
        let site = self.at_line(line);
        if site.is_empty() {
            site_at_line(&self.directives, line)
        } else {
            site
        }
    }
}

fn site_at_line(changes: &[(usize, CompletionSite)], line: usize) -> CompletionSite {
    let end = changes.partition_point(|&(start, _)| start <= line);
    changes[..end]
        .last()
        .map_or(CompletionSite::unrestricted(), |&(_, site)| site)
}

fn changes_from_events(mut events: Vec<(usize, Platforms, bool)>) -> Vec<(usize, CompletionSite)> {
    events.sort_unstable_by_key(|event| event.0);
    let mut changes = Vec::new();
    let mut blocked = [0usize; PLATFORM_CONTEXTS.len()];
    for group in events.chunk_by(|a, b| a.0 == b.0) {
        for &(_, excluded, entering) in group {
            for (i, count) in blocked.iter_mut().enumerate() {
                if excluded & (1 << i) != 0 {
                    if entering {
                        *count += 1
                    } else {
                        *count -= 1
                    }
                }
            }
        }
        let mut allowed = 0;
        for (i, &count) in blocked.iter().enumerate() {
            allowed |= Platforms::from(count == 0) << i;
        }
        changes.push((group[0].0, CompletionSite(allowed)));
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use unica_bsl_parser::parse;

    #[test]
    fn nested_branch_intersects_method_and_survives_unknown_inner_guard() {
        let source = "&AtClient\nProcedure P()\n#If WebClient Or Server Then\n#If Future Then\n X();\n#EndIf\n#EndIf\nEndProcedure";
        let contexts = CompletionContexts::new(&parse(source));
        assert_eq!(
            contexts.at_offset(source.find("X()").unwrap()).0,
            mask(|c| c == "webClient")
        );
        assert!(contexts.at_line(2).0 & mask(|c| c == "thinClient") != 0);
    }

    #[test]
    fn unclosed_parenthesis_and_unknown_symbol_preserve_candidates() {
        for condition in ["(Client", "Future"] {
            let source = format!("#If {condition} Then\nProcedure P()\nEndProcedure\n#EndIf");
            let contexts = CompletionContexts::new(&parse(&source));
            assert_eq!(contexts.at_line(2), CompletionSite(ALL), "{condition}");
        }
    }

    #[test]
    fn known_values_constrain_composite_guards_with_unknown_symbols() {
        for (condition, expected) in [
            ("AtServer", mask(|c| context_matches_symbol(c, "Server"))),
            (
                "Server And Future",
                mask(|c| context_matches_symbol(c, "Server")),
            ),
            ("Client Or Future", ALL),
            (
                "Not (Client Or Future)",
                mask(|c| !context_matches_symbol(c, "Client")),
            ),
            ("Server And Not Server And Future", 0),
        ] {
            let source = format!("#If {condition} Then\nProcedure P()\nEndProcedure\n#EndIf");
            assert_eq!(
                CompletionContexts::new(&parse(&source)).at_line(2).0,
                expected,
                "{condition}"
            );
        }
    }

    #[test]
    fn dead_branch_retains_enclosing_directive_only_for_the_caller() {
        let source = "&AtClient\nProcedure P()\n#If Server Then\n X();\n#EndIf\nEndProcedure";
        let contexts = CompletionContexts::new(&parse(source));
        let offset = source.find("X()").unwrap();
        assert!(contexts.at_offset(offset).is_empty());
        assert_eq!(contexts.caller_at_offset(offset), contexts.at_line(2));
    }

    #[test]
    fn server_transition_is_directional_and_requires_permission() {
        let source =
            "&AtClient\nProcedure P()\nEndProcedure\n&AtServer\nProcedure Q()\nEndProcedure";
        let contexts = CompletionContexts::new(&parse(source));
        let client = contexts.at_line(2);
        let server = contexts.at_line(5);
        assert!(!client.may_call(&server, false));
        assert!(client.may_call(&server, true));
        assert!(!server.may_call(&client, true));
        let mut external = server;
        external.restrict(ModuleRole::ExternalConnection, None);
        assert!(!client.may_call(&external, true));
        let mut impossible = client;
        impossible.restrict(ModuleRole::HttpService, None);
        assert!(!client.may_call(&impossible, true));
    }
}
