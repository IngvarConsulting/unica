use super::super::symbol_sets::SymbolWindow;
use super::*;
use unica_source_contract::location::SourceLocation;

fn section(name: &str, count: usize, limited: bool) -> ProviderSearchSection {
    let mut section = provider_search_test_execution(count, 8, limited)
        .result
        .sections
        .remove(0);
    section.identity = ProviderIdentity::new(ProviderRole::Symbol, "fixture");
    for hit in &mut section.hits {
        let SourceLocation::Addressed { source_set, .. } = &mut hit.location else {
            unreachable!()
        };
        *source_set = name.into();
    }
    section
}

fn pending() -> ProviderSearchSection {
    ProviderSearchSection::dependency_pending(
        ProviderIdentity::new(ProviderRole::Symbol, "fixture"),
        SearchRanking::Provider,
        SearchOrdering::Provider,
        vec![],
        vec!["private stderr".into()],
        "buildingIndex",
    )
    .expect("valid pending section")
}

fn page(
    store: &unica_navigation::result_store::SearchCursorStore,
    sets: Vec<(&str, ProviderSearchSection)>,
    limit: usize,
    cursor: Option<&str>,
) -> super::super::DomainResult {
    let mut binding = provider_search_test_binding(ProviderRole::Symbol, limit);
    binding.source_sets = sets.iter().map(|(name, _)| name.to_string()).collect();
    let mut window = SymbolWindow::new();
    for (name, result) in sets {
        window.push(name, result);
    }
    match window.finish() {
        Ok(window) => super::super::search_window_page(
            store,
            ProviderRole::Symbol,
            window,
            binding,
            cursor,
            &CancellationToken::new(),
            &|hits| Ok(vec![Default::default(); hits.len()]),
        ),
        Err(failure) => super::super::symbol_sets::failure_page(store, &binding, cursor, *failure),
    }
}

/// rule: INV.APP.CODE-SEARCH-RESULT-EVIDENCE
#[test]
fn symbol_sets_incomplete_zero_is_not_empty_and_partial_keeps_hits() {
    // S-3775-symbol-coverage
    let store = Default::default();
    for count in [0, 1] {
        let answer = page(
            &store,
            vec![("main", section("main", count, false)), ("ext", pending())],
            20,
            None,
        );
        assert_eq!(answer.ok, count == 1);
        let s = &answer.data.as_ref().unwrap()["matches"][0];
        assert_eq!(s["searchComplete"], false);
        assert_eq!(s["sourceCoverage"]["omitted"][0]["sourceSet"], "ext");
        assert_eq!(
            s["sourceCoverage"]["omitted"][0]["reason"],
            "dependencyPending"
        );
        assert_eq!(s["termination"]["retryable"], true);
        assert!(!format!("{answer:?}").contains("private stderr"));
        if count == 0 {
            assert_eq!(s["termination"]["code"], "dependencyPending");
            assert_eq!(s["termination"]["detailCode"], "buildingIndex");
        } else {
            assert_eq!(s["status"], "partial");
            assert_eq!(s["matches"]["relation"], "lowerBound");
            assert_eq!(s["hits"][0]["location"]["sourceSet"], "main");
        }
    }
    let empty = page(
        &store,
        vec![
            ("main", section("main", 0, false)),
            ("ext", section("ext", 0, false)),
        ],
        20,
        None,
    );
    assert!(empty.ok);
    assert_eq!(empty.data.unwrap()["matches"][0]["status"], "empty");
}

/// rule: INV.APP.SEARCH-CURSOR-OWNER
#[test]
fn symbol_sets_round_robin_retains_ranks_and_binds_the_last_index() {
    let store = Default::default();
    let answers = || {
        vec![
            ("main", section("main", 2, false)),
            ("ext", section("ext", 1, false)),
        ]
    };
    let mut cursor = None;
    for (name, rank) in [("main", 1), ("ext", 1), ("main", 2)] {
        let result = page(&store, answers(), 1, cursor.as_deref());
        let s = &result.data.as_ref().unwrap()["matches"][0];
        assert_eq!(s["hits"][0]["location"]["sourceSet"], name);
        assert_eq!(s["hits"][0]["rank"], rank);
        assert_eq!(
            s["matches"],
            json!({"returned":1,"total":3,"relation":"exact"})
        );
        cursor = result.cursor;
        if name == "main" && rank == 1 {
            let mut changed = answers();
            changed[1].1.index_build_id = Some("later".into());
            let stale = page(&store, changed, 1, cursor.as_deref());
            assert_eq!(stale.diagnostics[0]["code"], "stale_cursor");
            let incomplete = page(
                &store,
                vec![("main", section("main", 0, false)), ("ext", pending())],
                1,
                cursor.as_deref(),
            );
            assert_eq!(incomplete.diagnostics[0]["code"], "stale_cursor");
        }
    }
    assert!(cursor.is_none());
}

/// rule: INV.APP.CODE-SEARCH-RESULT-EVIDENCE
#[test]
fn symbol_sets_local_and_global_limits_remain_visible() {
    let store = Default::default();
    let mut broken = ProviderSearchSection::partial(
        ProviderIdentity::new(ProviderRole::Symbol, "fixture"),
        SearchRanking::Provider,
        SearchOrdering::Provider,
        section("main", 1, false).hits,
        vec!["private stderr".into()],
    )
    .unwrap();
    broken.additional_limit_reached = true;
    let answer = page(
        &store,
        vec![("main", broken), ("ext", section("ext", 0, false))],
        50,
        None,
    );
    let loss = &answer.data.as_ref().unwrap()["matches"][0]["sourceCoverage"]["limited"][0];
    assert_eq!(loss["reason"], "providerFailed");
    assert_eq!(loss["limitReached"], true);
    assert!(!format!("{answer:?}").contains("private stderr"));
    let mixed = page(
        &store,
        vec![("main", section("main", 50, true)), ("ext", pending())],
        50,
        None,
    );
    let s = &mixed.data.as_ref().unwrap()["matches"][0];
    assert_eq!(s["status"], "partial");
    assert_eq!(s["sourceCoverage"]["limited"][0]["reason"], "limitReached");
    assert_eq!(
        s["sourceCoverage"]["omitted"][0]["reason"],
        "dependencyPending"
    );
    let mut cursor = None;
    let mut counts = std::collections::BTreeMap::new();
    for _ in 0..4 {
        let sets = ["a", "b", "c", "d", "e"].map(|name| (name, section(name, 50, true)));
        let r = page(&store, sets.into(), 50, cursor.as_deref());
        let s = &r.data.as_ref().unwrap()["matches"][0];
        assert_eq!(s["status"], "limitReached");
        assert_eq!(s["searchComplete"], false);
        assert_eq!(s["matches"]["relation"], "lowerBound");
        for hit in s["hits"].as_array().unwrap() {
            *counts
                .entry(hit["location"]["sourceSet"].as_str().unwrap().to_owned())
                .or_insert(0) += 1;
        }
        cursor = r.cursor;
    }
    assert!(cursor.is_none());
    assert_eq!(counts.len(), 5);
    assert!(counts.values().all(|n| *n == 40));
}

/// rule: INV.APP.CODE-SEARCH-RESULT-EVIDENCE
#[test]
fn symbol_sets_window_boundary_distinguishes_full_from_truncated() {
    let store = Default::default();
    for total in [199, 200, 201] {
        let mut cursor = None;
        let mut returned = 0;
        loop {
            let sets = ["a", "b", "c", "d", "e"].map(|name| {
                let count = if name == "e" { total - 160 } else { 40 };
                (name, section(name, count, false))
            });
            let r = page(&store, sets.into(), 50, cursor.as_deref());
            assert!(r.ok);
            let s = &r.data.as_ref().unwrap()["matches"][0];
            assert_eq!(s["sourceCoverage"]["omitted"], json!([]));
            assert_eq!(s["sourceCoverage"]["limited"], json!([]));
            assert_eq!(s["sourceCoverage"]["complete"], total <= 200);
            assert_eq!(s["searchComplete"], total <= 200);
            assert_eq!(s["matches"]["total"], total);
            if total <= 200 {
                assert_eq!(s["status"], "ok");
                assert!(s["termination"].is_null());
                assert_eq!(s["matches"]["relation"], "exact");
            } else {
                assert_eq!(s["status"], "limitReached");
                assert_eq!(s["termination"]["code"], "limitReached");
                assert_eq!(s["matches"]["relation"], "lowerBound");
            }
            assert_eq!(
                r.warnings.iter().any(|w| w
                    .as_str()
                    .is_some_and(|text| text.contains("200") && text.contains("narrow the query"))),
                total >= 200
            );
            returned += s["hits"].as_array().unwrap().len();
            assert!(returned <= 200);
            cursor = r.cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(returned, total.min(200));
    }
}

/// rule: INV.APP.CODE-SEARCH-RESULT-EVIDENCE
#[test]
fn symbol_sets_full_window_keeps_an_index_limit_without_eviction() {
    let sets = ["a", "b", "c", "d"].map(|name| (name, section(name, 50, name == "d")));
    let r = page(&Default::default(), sets.into(), 50, None);
    let s = &r.data.as_ref().unwrap()["matches"][0];
    assert_eq!(s["searchComplete"], false);
    assert_eq!(s["matches"]["relation"], "lowerBound");
    assert_eq!(s["sourceCoverage"]["limited"][0]["sourceSet"], "d");
    assert_eq!(s["sourceCoverage"]["limited"][0]["reason"], "limitReached");
}

/// rule: INV.APP.SEARCH-CURSOR-OWNER
#[test]
fn symbol_sets_change_outside_global_window_invalidates_cursor() {
    let store = Default::default();
    let sets = || ["a", "b", "c", "d", "e"].map(|name| (name, section(name, 50, false)));
    let first = page(&store, sets().into(), 50, None);
    let s = &first.data.as_ref().unwrap()["matches"][0];
    assert_eq!(s["status"], "limitReached");
    assert_eq!(s["sourceCoverage"]["limited"], json!([]));
    let mut changed = sets();
    changed[4].1.hits[49].snippet = "changed".into();
    let next = page(
        &store,
        changed.into(),
        50,
        Some(first.cursor.as_deref().unwrap()),
    );
    assert_eq!(next.diagnostics[0]["code"], "stale_cursor");
}

/// rule: INV.APP.CODE-SEARCH-RESULT-EVIDENCE
#[test]
fn symbol_sets_preserve_cancellation_deadline_and_unavailable_source() {
    let calls = Arc::new(AtomicUsize::new(0));
    let registry = CodeIntelligenceRegistry::new(vec![Arc::new(SectionSearchProvider {
        calls: calls.clone(),
        section: section("main", 1, false),
    })])
    .unwrap();
    let resolutions = AtomicUsize::new(0);
    let run = |token: &CancellationToken, timeout| {
        super::super::symbol_sets::search(
            &["main".into(), "ext".into()],
            &registry,
            &SearchRequest {
                query: "Needle".into(),
                limit: 200,
            },
            token,
            CodeIntelligenceDeadlines::for_test(timeout),
            |name| {
                resolutions.fetch_add(1, Ordering::SeqCst);
                (name == "main").then(selected_role_test_context)
            },
        )
    };
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let error = run(&cancelled, Duration::from_secs(1)).err().unwrap();
    assert_eq!(error.diagnostics[0]["code"], "cancelled");
    let expired = run(&CancellationToken::new(), Duration::ZERO)
        .err()
        .unwrap();
    let s = &expired.data.as_ref().unwrap()["matches"][0];
    assert_eq!(s["termination"]["code"], "deadlineExceeded");
    assert_eq!(s["sourceCoverage"]["omitted"].as_array().unwrap().len(), 2);
    assert_eq!(resolutions.load(Ordering::SeqCst), 0);
    let window = run(&CancellationToken::new(), Duration::from_secs(2)).unwrap();
    assert_eq!(resolutions.load(Ordering::SeqCst), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(window.hits.len(), 1);
    let omitted = &window.section["sourceCoverage"]["omitted"][0];
    assert_eq!(omitted["sourceSet"], "ext");
    assert_eq!(omitted["reason"], "providerUnavailable");
}

/// rule: INV.APP.SEARCH-CURSOR-OWNER
#[test]
fn symbol_sets_continuation_passes_admission_with_all_sources() {
    use crate::infrastructure::daemon::protocol::InvocationRequest;
    use crate::infrastructure::daemon::server::V5CanonicalInvocationRuntime;
    use unica_execution::clock::TokioClock;
    use unica_execution::invocation_store::ToolIdentity;

    struct PerSource;
    impl CodeIntelligenceProvider for PerSource {
        fn identity(&self) -> ProviderIdentity {
            ProviderIdentity::new(ProviderRole::Symbol, "fixture")
        }

        fn capabilities(&self) -> &[ProviderCapability] {
            &[ProviderCapability::Search]
        }

        fn search(
            &self,
            _: &SearchRequest,
            context: &CodeIntelligenceContext,
            _: ProviderDeadline,
            _: &CancellationToken,
        ) -> ProviderSearchSection {
            section(context.source_root.source_set.as_deref().unwrap(), 1, false)
        }
    }

    let workspace = role_search_workspace();
    let root = workspace.path();
    std::fs::create_dir(root.join("ext")).unwrap();
    std::fs::copy(
        root.join("src/Configuration.xml"),
        root.join("ext/Configuration.xml"),
    )
    .unwrap();
    let project = root.join("v8project.yaml");
    let mut yaml = std::fs::read_to_string(&project).unwrap();
    yaml.push_str("  - name: ext\n    type: EXTENSION\n    path: ext\n");
    std::fs::write(project, yaml).unwrap();
    let runtime = V5CanonicalInvocationRuntime::new(
        Arc::new(
            super::super::CanonicalV13ReadService::with_search_providers_for_test(vec![Arc::new(
                PerSource,
            )]),
        ),
        Arc::new(TokioClock),
    );
    let mut arguments = json!({"query":"Needle", "role":"symbol", "limit":1});
    for name in ["ext", "main"] {
        let request = InvocationRequest::new(
            ToolIdentity::Search,
            arguments.clone(),
            std::fs::canonicalize(root).unwrap().to_string_lossy(),
            7_000,
        )
        .unwrap();
        let result = runtime
            .bind(request)
            .unwrap()
            .prepare()
            .unwrap()
            .execute(CancellationToken::new())
            .unwrap();
        assert!(result.ok, "{result:?}");
        let s = &result.data.as_ref().unwrap()["matches"][0];
        assert_eq!(s["hits"][0]["location"]["sourceSet"], name);
        assert_eq!(s["sourceCoverage"]["searched"], json!(["ext", "main"]));
        assert_eq!(result.cursor.is_some(), name == "ext");
        arguments["cursor"] = json!(result.cursor);
    }
}
