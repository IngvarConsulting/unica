//! Finds an exact position between the existing directives of a named region.

use super::{
    line_end, local_line_ending_at, reject_lone_cr_line_endings, safe_line_start, InsertionSite,
    LeadingSeparator, Position,
};
use crate::input::{RegionEdge, RegionSelector};
use unica_bsl_parser::RegionMarker;
use unica_source_contract::proposal::{ApplyPlanError, ApplyPlanErrorKind};
use unica_xml_format::text::{resolve_observed_line_ending, SourceTextSnapshot};

#[derive(Clone, Copy)]
pub(super) struct RegionInsertion {
    open: usize,
    close: usize,
    body_start: usize,
    body_end: usize,
    pub(super) site: InsertionSite,
}

impl RegionInsertion {
    pub(super) fn kept_markers(self, repeated: Self, inserted: usize) -> bool {
        self.open == repeated.open && self.close + inserted == repeated.close
    }

    pub(super) fn body_range(self) -> std::ops::Range<usize> {
        self.body_start..self.body_end
    }
}

pub(super) fn locate_region_insertion(
    snapshot: &SourceTextSnapshot,
    markers: &[RegionMarker],
    selector: &RegionSelector,
    path: &str,
) -> Result<RegionInsertion, ApplyPlanError> {
    let invalid =
        |message| ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(path);
    reject_lone_cr_line_endings(snapshot).map_err(|_| invalid("unsupported BSL line endings"))?;
    let (open, close) = region_bounds(markers, &selector.names)
        .map_err(|(kind, message)| ApplyPlanError::new(kind, message).at_path(path))?;

    let text = snapshot.decoded_text();
    let open_line = safe_line_start(text, open);
    let start = line_end(text, open);
    let end = safe_line_start(text, close);
    if start > end
        || !text[open_line..open].trim().is_empty()
        || !text[end..close].trim().is_empty()
    {
        return Err(invalid(
            "region insertion requires separate opening and closing directive lines",
        ));
    }
    let (offset, position) = match selector.edge {
        // After the opening line, so a repeat compares the text after it.
        RegionEdge::Start => (start, Position::After),
        // Before the closing line, so a repeat compares the text before it.
        RegionEdge::End => (end, Position::Before),
    };
    let eol = resolve_observed_line_ending(snapshot, local_line_ending_at(text, offset, position))
        .map_err(|_| invalid("region line ending cannot be resolved from the observed source"))?;

    Ok(RegionInsertion {
        open,
        close,
        body_start: start,
        body_end: end,
        site: InsertionSite {
            offset,
            head_end: offset,
            position,
            eol,
            leading_separator: LeadingSeparator::None,
        },
    })
}

fn region_bounds(
    markers: &[RegionMarker],
    names: &[String],
) -> Result<(usize, usize), (ApplyPlanErrorKind, &'static str)> {
    let folded = names
        .iter()
        .map(|name| name.to_lowercase())
        .collect::<Vec<_>>();
    let mut matched = vec![0; names.len()];
    let mut open = Vec::<(usize, bool)>::new();
    let mut bounds = None;

    for marker in markers {
        if marker.is_start {
            let depth = open.len();
            let name = marker.name.as_deref().ok_or((
                ApplyPlanErrorKind::InvalidSource,
                "a BSL region opening directive has no name",
            ))?;
            let matches_path = open.last().is_none_or(|(_, matches)| *matches)
                && names.get(depth).is_some_and(|expected| {
                    // An ambiguity at any ancestor makes the whole path unsafe.
                    if name.to_lowercase() == folded[depth] {
                        matched[depth] += 1;
                    }
                    name == expected
                });
            open.push((marker.range.start, matches_path));
        } else {
            let (opening, matches_path) = open.pop().ok_or((
                ApplyPlanErrorKind::InvalidSource,
                "a BSL region closing directive has no opening directive",
            ))?;
            if matches_path && open.len() + 1 == names.len() {
                bounds = Some((opening, marker.range.start));
            }
        }
    }

    if !open.is_empty() {
        return Err((
            ApplyPlanErrorKind::InvalidSource,
            "a BSL region has no closing directive",
        ));
    }
    if matched.into_iter().any(|count| count > 1) {
        return Err((
            ApplyPlanErrorKind::InvalidState,
            "region selector matches ambiguous sibling names",
        ));
    }
    bounds.ok_or((
        ApplyPlanErrorKind::NotFound,
        "region selector did not identify an existing BSL region",
    ))
}
