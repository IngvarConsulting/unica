use super::super::{DescriptorHeadReadError, FindBuildError, NameSearchOutcome, RegistrationCache};
use super::*;
use crate::application::v13::find::NameRanker;
use std::sync::atomic::{AtomicUsize, Ordering};
use unica_workspace::test_support::retained_read_probe::RetainedReadProbe;

// Opening counts on this path exclude extra confirmation after an oplock break.
struct OrdinaryReads(bool);
impl OrdinaryReads {
    fn enter() -> Self {
        Self(super::super::ranked_names::TEST_PORTABLE.replace(true))
    }
}
impl Drop for OrdinaryReads {
    fn drop(&mut self) {
        super::super::ranked_names::TEST_PORTABLE.set(self.0)
    }
}
fn replayable(cache: &RegistrationCache) -> bool {
    cache.search_descriptors.lock().unwrap().ready_for_test()
}
pub(super) fn stable() -> Arc<RegistrationCache> {
    Arc::new(RegistrationCache::with_settle_window_for_test(
        Duration::ZERO,
    ))
}

pub(super) fn search(
    builder: &WorkspaceFindDirectoryBuilder,
    fixture: &Fixture,
    cache: &Arc<RegistrationCache>,
    query: &str,
) -> Result<NameSearchOutcome, FindBuildError> {
    let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
    let source = LayoutFindSource::new("main", SourceSetKind::Configuration, &root)
        .with_registration_cache(Arc::clone(cache));
    builder.search_names(
        &[source],
        NameRanker::new(FindRequest::new(query).unwrap(), [], 20, None),
        ProviderDeadline::from_budget(Duration::from_secs(7)),
        &CancellationToken::new(),
    )
}

fn counting_builder(count: &Arc<AtomicUsize>) -> WorkspaceFindDirectoryBuilder {
    let count = Arc::clone(count);
    WorkspaceFindDirectoryBuilder::default().with_head_reader(Arc::new(move |file, relative| {
        count.fetch_add(1, Ordering::Relaxed);
        super::super::read_descriptor_head_prefix(file, relative)
    }))
}

#[test]
fn name_search_rechecks_nested_fields_beyond_the_head_and_drops_deleted_paths() {
    let fixture = Fixture::new();
    let cache = stable();
    let count = Arc::new(AtomicUsize::new(0));
    let builder = counting_builder(&count);
    let path = fixture.source.join("Catalogs/Валюты.xml");
    let descriptor = |field: &str| {
        owner("Валюты","Catalog","Валюты",&format!(
        "{}<TabularSection><Properties><Name>Lines</Name></Properties><ChildObjects><Attribute><Properties><Name>{field}</Name></Properties></Attribute></ChildObjects></TabularSection>"," ".repeat(DESCRIPTOR_HEAD_BYTES)))
    };
    write(&path, &descriptor("OldField"));
    let run = |query| search(&builder, &fixture, &cache, query).unwrap().names;
    let first = run("OldField");
    assert_eq!(
        first.candidates[0].1.at(),
        "main:Catalog.Валюты.TabularSection.Lines.Attribute.OldField"
    );
    let reads = count.swap(0, Ordering::Relaxed);
    assert!(reads > 0);
    let warm = Arc::clone(&cache.search_descriptors.lock().unwrap());
    assert_eq!(run("OldField"), first);
    assert_eq!(
        count.swap(0, Ordering::Relaxed),
        reads - warm.keys().filter(|p| warm.guarded_for_test(p)).count()
    );
    let after = Arc::clone(&cache.search_descriptors.lock().unwrap());
    assert_eq!(after.len(), warm.len());
    for (path, (_, block)) in warm.iter() {
        assert!(Arc::ptr_eq(block, &after[path].1));
    }
    let unchanged = after
        .keys()
        .filter(|p| p.as_path() != Path::new("Catalogs/Валюты.xml") && after.guarded_for_test(p))
        .count();
    let replacement = path.with_extension("new");
    write(&replacement, &descriptor("NewField"));
    fs::rename(replacement, &path).unwrap();
    assert_eq!(
        run("NewField").candidates[0].1.at(),
        "main:Catalog.Валюты.TabularSection.Lines.Attribute.NewField"
    );
    assert_eq!(count.load(Ordering::Relaxed), reads - unchanged);
    let changed = Arc::clone(&cache.search_descriptors.lock().unwrap());
    let replaced: Vec<_> = warm
        .iter()
        .filter(|(p, (_, block))| !Arc::ptr_eq(block, &changed[*p].1))
        .map(|(p, _)| p.as_path())
        .collect();
    assert_eq!(replaced, vec![Path::new("Catalogs/Валюты.xml")]);
    assert!(run("OldField").nearest);
    fs::remove_file(&path).unwrap();
    // Directory timestamps can change after remove_file returns. Separate
    // deletion and the single stable search as in the registration cache tests.
    std::thread::sleep(Duration::from_millis(50));
    assert!(run("NewField").nearest);
    assert!(!cache
        .search_descriptors
        .lock()
        .unwrap()
        .contains_key(Path::new("Catalogs/Валюты.xml")));
    write(&path, &descriptor("OldField"));
    assert_eq!(run("OldField"), first);
}

/// rule: INV.SEARCH.NAMES-PARTIAL-RESULTS
#[test]
fn name_search_retries_unreadable_and_unsettled_descriptors() {
    let fixture = Fixture::new();
    let cache = stable();
    let count = Arc::new(AtomicUsize::new(0));
    let attempts = Arc::clone(&count);
    let builder = WorkspaceFindDirectoryBuilder::default().with_head_reader(Arc::new(
        move |file, relative| {
            if relative == Path::new("Catalogs/Валюты.xml")
                && attempts.fetch_add(1, Ordering::Relaxed) == 0
            {
                return Err(DescriptorHeadReadError::Local(
                    io::ErrorKind::PermissionDenied,
                ));
            }
            super::super::read_descriptor_head_prefix(file, relative)
        },
    ));
    let run = |cache| search(&builder, &fixture, cache, "Валюты").unwrap();
    assert_eq!(run(&cache).omissions.total, 1);
    let recovered = run(&cache);
    assert_eq!(recovered.omissions.total, 0);
    assert_eq!(recovered.names.candidates[0].1.at(), "main:Catalog.Валюты");
    let covered = cache
        .search_descriptors
        .lock()
        .unwrap()
        .guarded_for_test(Path::new("Catalogs/Валюты.xml"));
    let expected = if covered { 2 } else { 3 };
    assert_eq!(run(&cache).names, recovered.names);
    assert_eq!(count.load(Ordering::Relaxed), expected);
    let young = Arc::new(RegistrationCache::with_settle_window_for_test(
        Duration::MAX,
    ));
    for _ in 0..2 {
        assert_eq!(run(&young).names, recovered.names);
    }
    assert_eq!(count.load(Ordering::Relaxed), expected + 2);
}

/// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
#[test]
fn name_search_directory_checks_do_not_grow_with_file_count() {
    let fixture = Fixture::new();
    let probe = RetainedReadProbe::watch(&fixture.source);
    let cache = stable();
    let run = || {
        search(
            &WorkspaceFindDirectoryBuilder::default(),
            &fixture,
            &cache,
            "Валюты",
        )
        .unwrap();
        probe.take_validations()
    };
    let cold = run();
    let warm = run();
    assert!(cold > 0 && warm > 0);
    write(
        &fixture.source.join("Catalogs/First.xml"),
        &owner("First", "Catalog", "Extra", ""),
    );
    let before = run();
    assert!(before > 0);
    assert_eq!(run(), warm);
    for i in 0..10 {
        let name = format!("Extra{i}");
        write(
            &fixture.source.join(format!("Catalogs/{name}.xml")),
            &owner(&name, "Catalog", "Extra", ""),
        );
    }
    let after = run();
    let warm_after = run();
    assert_eq!(after, before);
    assert_eq!(warm_after, warm);
}

/// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
#[test]
fn name_search_checks_membership_and_replacement_even_on_a_warm_hit() {
    for warm in [false, true] {
        for (target, expected) in [
            (None, RefusalCode::ConcurrentChange),
            (Some("Catalogs/Валюты/Forms"), RefusalCode::InvalidSource),
            (Some(""), RefusalCode::InvalidSource),
        ] {
            let fixture = Fixture::new();
            let cache = stable();
            let base = WorkspaceFindDirectoryBuilder::default();
            if warm {
                search(&base, &fixture, &cache, "Валюты").unwrap();
            }
            let probe = RetainedReadProbe::watch(&fixture.source);
            let warm = warm && replayable(&cache);
            let base = if warm {
                base.with_head_reader(Arc::new(|_, _| panic!("expected replay")))
            } else {
                base
            };
            let original = Arc::clone(&cache.search_descriptors.lock().unwrap());
            let path = fixture.source.clone();
            let builder = WorkspaceFindDirectoryBuilder {
                before_confirmation: Some(Box::new(move || {
                    if warm {
                        assert!(probe.take().is_empty(), "expected replay without listing")
                    }
                    write(
                        &path.join("Catalogs/Валюты/Forms/Added.xml"),
                        &owner("Added", "Form", "Added", ""),
                    );
                    if let Some(target) = target {
                        let dir = if target.is_empty() {
                            path.clone()
                        } else {
                            path.join(target)
                        };
                        fs::rename(&dir, dir.with_extension("old")).unwrap_or_else(|e| {
                            panic!("warm={warm} target={target:?} rename failed {e:?}")
                        });
                        fs::create_dir(&dir).unwrap();
                    }
                })),
                ..base
            };
            let err = search(&builder, &fixture, &cache, "Валюты")
                .err()
                .expect("changed source refused");
            assert_eq!(err.code(), expected, "warm={warm} target={target:?}");
            assert!(Arc::ptr_eq(
                &original,
                &cache.search_descriptors.lock().unwrap()
            ));
        }
    }
}

#[test]
fn name_search_late_publication_cannot_overwrite_a_newer_pass() {
    let fixture = Fixture::new();
    let cache = stable();
    let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
    let source = LayoutFindSource::new("main", SourceSetKind::Configuration, &root)
        .with_registration_cache(Arc::clone(&cache));
    let late = super::super::NameWalk::begin(
        &source,
        ProviderDeadline::from_budget(Duration::from_secs(5)),
        &CancellationToken::new(),
    )
    .unwrap();
    let builder = WorkspaceFindDirectoryBuilder::default();
    search(&builder, &fixture, &cache, "Валюты").unwrap();
    let newer = Arc::clone(&cache.search_descriptors.lock().unwrap());
    assert!(!newer.is_empty());
    late.publish();
    assert!(Arc::ptr_eq(
        &newer,
        &cache.search_descriptors.lock().unwrap()
    ));
}

#[test]
fn name_search_rechecks_visited_directories_on_early_concurrent_change() {
    let fixture = Fixture::new();
    let cache = stable();
    // Forms is closed before the first template is read. Windows does not
    // permit renaming a directory with an open descendant.
    let forms = fixture.source.join("Catalogs/Валюты/Forms");
    let builder = WorkspaceFindDirectoryBuilder::default().with_head_reader(Arc::new(
        move |file, relative| {
            if relative == Path::new("Catalogs/Валюты/Templates/Печать.xml") {
                fs::rename(&forms, forms.with_extension("old")).unwrap();
                fs::create_dir(&forms).unwrap();
                return Err(DescriptorHeadReadError::Local(io::ErrorKind::NotFound));
            }
            super::super::read_descriptor_head_prefix(file, relative)
        },
    ));
    let error = search(&builder, &fixture, &cache, "Валюты").err().unwrap();
    assert_eq!(error.code(), RefusalCode::InvalidSource);
    assert!(cache.search_descriptors.lock().unwrap().is_empty());
}

#[test]
fn live_name_search_skips_nested_forms_when_owner_exceeds_read_budget() {
    use crate::infrastructure::debug_sources::MAX_DESCRIPTOR_BYTES;
    let fixture = Fixture::new();
    fs::OpenOptions::new()
        .write(true)
        .open(fixture.source.join("Catalogs/Валюты.xml"))
        .unwrap()
        .set_len(MAX_DESCRIPTOR_BYTES as u64 + 1)
        .unwrap();
    let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
    let source = LayoutFindSource::new("main", SourceSetKind::Configuration, &root);
    let query = "ФормаЭлемента";
    let page = WorkspaceFindDirectoryBuilder::default()
        .live_name_page(
            &[source],
            FindRequest::new(query).unwrap(),
            query,
            None,
            20,
            vec![],
            ProviderDeadline::from_budget(Duration::from_secs(7)),
            &CancellationToken::new(),
        )
        .unwrap();
    assert_eq!(page.omissions.total, 1);
    assert!(page.items.is_empty());
}

#[test]
fn name_search_respects_host_case_rules_when_scanning_nested_families() {
    let fixture = Fixture::new();
    let cache = stable();
    let builder = WorkspaceFindDirectoryBuilder::default();
    let run = || {
        search(&builder, &fixture, &cache, "ФормаЭлемента")
            .unwrap()
            .names
    };
    let original = run();
    assert!(!original.nearest);
    let forms = fixture.source.join("Catalogs/Валюты/Forms");
    let temp = forms.with_file_name("staging");
    fs::rename(&forms, &temp).unwrap();
    fs::rename(&temp, forms.with_file_name("forms")).unwrap();
    if forms.is_dir() {
        assert_eq!(run(), original);
    } else {
        assert!(run().nearest);
    }
}

#[test]
fn name_search_does_not_publish_after_cancellation_at_confirmation() {
    let fixture = Fixture::new();
    let cache = stable();
    let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
    let source = LayoutFindSource::new("main", SourceSetKind::Configuration, &root)
        .with_registration_cache(Arc::clone(&cache));
    let token = CancellationToken::new();
    let cancel = token.clone();
    let builder = WorkspaceFindDirectoryBuilder {
        before_confirmation: Some(Box::new(move || cancel.cancel())),
        ..Default::default()
    };
    let err = builder
        .search_names(
            &[source],
            NameRanker::new(FindRequest::new("Валюты").unwrap(), [], 20, None),
            ProviderDeadline::from_budget(Duration::from_secs(7)),
            &token,
        )
        .err()
        .unwrap();
    assert_eq!(err.code(), RefusalCode::Cancelled);
    assert!(cache.search_descriptors.lock().unwrap().is_empty());
}

// stable() disables the production settle window. As in the registration
// cache tests, separate setup and mutation by at least one filesystem tick.
fn settled_pair_cache() -> Arc<RegistrationCache> {
    std::thread::sleep(Duration::from_millis(50));
    stable()
}

fn paired_owner(fixture: &Fixture, name: &str) -> std::path::PathBuf {
    let dir = fixture.source.join("Catalogs").join(name);
    fs::create_dir(&dir).unwrap();
    write(
        &dir.with_extension("xml"),
        &owner(name, "Catalog", name, ""),
    );
    dir
}

/// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
#[test]
fn name_search_paired_owner_saves_one_open_but_keeps_confirmation() {
    let _ordinary = OrdinaryReads::enter();
    let fixture = Fixture::new();
    let dir = paired_owner(&fixture, "Alpha");
    let probe = RetainedReadProbe::watch(&dir);
    let builder = WorkspaceFindDirectoryBuilder::default();
    let cache = stable();
    for _ in 0..2 {
        let (opens, lists) = (2, 1);
        let found = search(&builder, &fixture, &cache, "Alpha").unwrap();
        assert_eq!(found.names.candidates[0].1.at(), "main:Catalog.Alpha");
        assert!(probe.take_validations() > 0);
        assert_eq!(probe.take_directory_opens(), opens);
        assert_eq!(probe.take().len(), lists);
    }
    // A name between the directory and its XML forces ordinary descent.
    write(&dir.with_extension("aaa"), "ignored");
    search(&builder, &fixture, &cache, "Alpha").unwrap();
    assert_eq!(probe.take_directory_opens(), 3);
}

/// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
#[test]
fn name_search_paired_owner_preserves_early_removal_and_replacement_errors() {
    for replace in [false, true] {
        let fixture = Fixture::new();
        let dir = paired_owner(&fixture, "Alpha");
        let cache = settled_pair_cache();
        let builder = WorkspaceFindDirectoryBuilder::default().with_head_reader(Arc::new(
            move |file, relative| {
                if relative == Path::new("Catalogs/Alpha.xml") {
                    fs::rename(&dir, dir.with_extension("old")).unwrap();
                    if replace {
                        fs::create_dir(&dir).unwrap();
                    }
                }
                super::super::read_descriptor_head_prefix(file, relative)
            },
        ));
        let err = search(&builder, &fixture, &cache, "Alpha").err().unwrap();
        assert_eq!(
            err.code(),
            if replace {
                RefusalCode::InvalidSource
            } else {
                RefusalCode::ConcurrentChange
            }
        );
        assert!(cache.search_descriptors.lock().unwrap().is_empty());
    }
}

/// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
#[test]
fn name_search_paired_owner_confirms_absence_before_publishing() {
    for replace in [false, true] {
        let fixture = Fixture::new();
        let dir = paired_owner(&fixture, "Alpha");
        let cache = settled_pair_cache();
        let base = WorkspaceFindDirectoryBuilder::default();
        search(&base, &fixture, &cache, "Alpha").unwrap();
        let original = Arc::clone(&cache.search_descriptors.lock().unwrap());
        let builder = WorkspaceFindDirectoryBuilder {
            before_confirmation: Some(Box::new(move || {
                if replace {
                    fs::rename(&dir, dir.with_extension("old")).unwrap();
                    fs::create_dir(&dir).unwrap();
                }
                write(
                    &dir.join("Forms/NewForm.xml"),
                    &owner("NewForm", "Form", "NewForm", ""),
                );
            })),
            ..base
        };
        let err = search(&builder, &fixture, &cache, "Alpha").err().unwrap();
        assert_eq!(
            err.code(),
            if replace {
                RefusalCode::InvalidSource
            } else {
                RefusalCode::ConcurrentChange
            }
        );
        assert!(Arc::ptr_eq(
            &original,
            &cache.search_descriptors.lock().unwrap()
        ));
        let found = search(
            &WorkspaceFindDirectoryBuilder::default(),
            &fixture,
            &cache,
            "NewForm",
        )
        .unwrap();
        assert_eq!(
            found.names.candidates[0].1.at(),
            "main:Catalog.Alpha.Form.NewForm"
        );
    }
}

#[test]
fn name_search_paired_owner_lists_once_and_rechecks_after_a_change() {
    use unica_workspace::test_support::retained_read_probe::RetainedRead;
    let fixture = Fixture::new();
    let dir = paired_owner(&fixture, "Alpha");
    write(
        &dir.join("Forms/Existing.xml"),
        &owner("Existing", "Form", "Existing", ""),
    );
    let probe = RetainedReadProbe::watch(&dir);
    let base = WorkspaceFindDirectoryBuilder::default();
    let found = search(&base, &fixture, &stable(), "Existing").unwrap();
    assert_eq!(
        found.names.candidates[0].1.at(),
        "main:Catalog.Alpha.Form.Existing"
    );
    let enumerations = || {
        probe
            .take()
            .into_iter()
            .filter(|e| matches!(e,RetainedRead::Listed(path) if path.as_os_str().is_empty()))
            .count()
    };
    let lists = enumerations();
    assert!((1..=2).contains(&lists));
    // A later descriptor changes an already scanned owner's family set.
    let cache = settled_pair_cache();
    let builder = base.with_head_reader(Arc::new(move |file, relative| {
        if relative == Path::new("Catalogs/Валюты.xml") {
            write(
                &dir.join("Templates/NewTemplate.xml"),
                &owner("NewTemplate", "Template", "NewTemplate", ""),
            );
        }
        super::super::read_descriptor_head_prefix(file, relative)
    }));
    let found = search(&builder, &fixture, &cache, "NewTemplate").unwrap();
    assert_eq!(
        found.names.candidates[0].1.at(),
        "main:Catalog.Alpha.Template.NewTemplate"
    );
}

#[test]
fn name_search_paired_owner_without_settled_times_keeps_both_checks() {
    let _ordinary = OrdinaryReads::enter();
    let fixture = Fixture::new();
    let dir = paired_owner(&fixture, "Alpha");
    let probe = RetainedReadProbe::watch(&dir);
    let young = Arc::new(RegistrationCache::with_settle_window_for_test(
        Duration::MAX,
    ));
    let found = search(
        &WorkspaceFindDirectoryBuilder::default(),
        &fixture,
        &young,
        "Alpha",
    )
    .unwrap();
    assert_eq!(found.names.candidates[0].1.at(), "main:Catalog.Alpha");
    assert_eq!(probe.take_directory_opens(), 3);
}

/// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
#[test]
fn name_search_paired_owner_rechecks_collection_after_previous_descent() {
    for replace in [false, true] {
        let fixture = Fixture::new();
        let first = paired_owner(&fixture, "Alpha");
        write(
            &first.join("Forms/Existing.xml"),
            &owner("Existing", "Form", "Existing", ""),
        );
        let later = paired_owner(&fixture, "Beta");
        let cache = settled_pair_cache();
        let builder = WorkspaceFindDirectoryBuilder::default().with_head_reader(Arc::new(
            move |file, relative| {
                if relative == Path::new("Catalogs/Alpha/Forms/Existing.xml") {
                    fs::rename(&later, later.with_extension("old")).unwrap();
                    if replace {
                        fs::create_dir(&later).unwrap();
                    }
                }
                super::super::read_descriptor_head_prefix(file, relative)
            },
        ));
        let err = search(&builder, &fixture, &cache, "Beta").err().unwrap();
        assert_eq!(
            err.code(),
            if replace {
                RefusalCode::InvalidSource
            } else {
                RefusalCode::ConcurrentChange
            }
        );
        assert!(cache.search_descriptors.lock().unwrap().is_empty());
    }
}

/// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
#[test]
fn name_search_nested_payloads_do_not_name_forms_or_templates() {
    let fixture = Fixture::new();
    let owner = fixture.source.join("Catalogs/Валюты");
    let builder = WorkspaceFindDirectoryBuilder::default();
    let cache = stable();
    let run = |query| search(&builder, &fixture, &cache, query);
    let original = run("Печать").unwrap().names;
    for family in ["Forms", "Templates"] {
        let dir = owner.join(family);
        fs::create_dir(dir.join("PayloadOnly")).unwrap();
        write(&dir.join("Unrelated"), "ignored");
    }
    assert!(run("PayloadOnly").unwrap().names.nearest);
    assert!(run("Unrelated").unwrap().names.nearest);
    assert_eq!(run("Печать").unwrap().names, original);
    assert_eq!(
        run("Обновить").unwrap().names.candidates[0].1.at(),
        "main:Catalog.Валюты.Command.Обновить"
    );
    fs::create_dir(owner.join("Forms/Broken.xml")).unwrap();
    assert_eq!(
        run("Broken").err().unwrap().code(),
        RefusalCode::InvalidSource
    );
}

/// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
#[test]
fn name_search_reports_a_payload_removed_after_listing() {
    let fixture = Fixture::new();
    let cache = stable();
    let forms = fixture.source.join("Catalogs/Валюты/Forms");
    let payload = forms.join("ZPayload");
    fs::create_dir(&payload).unwrap();
    write(
        &forms.join("Alpha.xml"),
        &owner("Alpha", "Form", "Alpha", ""),
    );
    let previous = Arc::clone(&cache.search_descriptors.lock().unwrap());
    let builder = WorkspaceFindDirectoryBuilder::default().with_head_reader(Arc::new(
        move |file, relative| {
            if relative == Path::new("Catalogs/Валюты/Forms/Alpha.xml") {
                fs::rename(&payload, payload.with_extension("old")).unwrap();
            }
            super::super::read_descriptor_head_prefix(file, relative)
        },
    ));
    let err = search(&builder, &fixture, &cache, "Alpha").err().unwrap();
    assert!(forms.join("ZPayload.old").is_dir());
    assert_eq!(err.code(), RefusalCode::ConcurrentChange);
    assert_eq!(
        err,
        super::super::child_read_error(io::ErrorKind::NotFound.into())
    );
    assert!(Arc::ptr_eq(
        &previous,
        &cache.search_descriptors.lock().unwrap()
    ));
}

/// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
#[test]
fn name_search_reuses_only_confirmed_blocks_and_updates_one_descriptor() {
    let fixture = Fixture::new();
    let cache = stable();
    let baseline = Arc::new(RegistrationCache::with_settle_window_for_test(
        Duration::MAX,
    ));
    let builder = WorkspaceFindDirectoryBuilder::default();
    let compare = |query| {
        let actual = search(&builder, &fixture, &cache, query).unwrap();
        let wanted = search(&builder, &fixture, &baseline, query).unwrap();
        assert_eq!(actual.names, wanted.names);
        assert_eq!(actual.omissions.total, wanted.omissions.total);
        assert_eq!(actual.present, wanted.present);
        actual.names
    };
    let snapshot = || Arc::clone(&cache.search_descriptors.lock().unwrap());
    let owner_path = Path::new("Catalogs/Валюты.xml");
    let child_path = Path::new("Catalogs/Валюты/Forms/ФормаЭлемента.xml");
    let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
    let source = LayoutFindSource::new("main", SourceSetKind::Configuration, &root)
        .with_registration_cache(Arc::clone(&cache));
    builder
        .build(
            std::slice::from_ref(&source),
            ProviderDeadline::from_budget(Duration::from_secs(7)),
            &CancellationToken::new(),
        )
        .unwrap();
    let live = builder
        .live_name_page(
            &[source],
            FindRequest::new("Валюты").unwrap(),
            "Валюты",
            None,
            20,
            vec![],
            ProviderDeadline::from_budget(Duration::from_secs(7)),
            &CancellationToken::new(),
        )
        .unwrap();
    assert!(!live.items.is_empty());
    assert!(snapshot().is_empty());
    compare("Валюты");
    let first = snapshot();
    assert!(first[owner_path].1.index.is_some());
    assert!(first[child_path].1.index.is_some());
    assert!(first[Path::new("Configuration.xml")].1.index.is_none());
    for query in [
        "Курсы",
        "Валюы",
        "Каталог",
        "Forms/ФормаЭлемента.xml",
        "Обновить",
    ] {
        compare(query);
        let current = snapshot();
        assert!(Arc::ptr_eq(&first[owner_path].1, &current[owner_path].1));
        assert!(Arc::ptr_eq(&first[child_path].1, &current[child_path].1));
    }
    assert!(baseline.search_descriptors.lock().unwrap().is_empty());
    let changed = fixture.source.join("Catalogs/changed.tmp");
    write(
        &changed,
        &owner(
            "Валюты",
            "Catalog",
            "Новый заголовок",
            "<Attribute><Properties><Name>Bad:Name</Name></Properties></Attribute>\
         <Attribute><Properties><Name>Активность</Name></Properties></Attribute>",
        ),
    );
    fs::rename(changed, fixture.source.join(owner_path)).unwrap();
    let next = compare("Активность");
    assert_eq!(
        next.candidates[0].1.at(),
        "main:Catalog.Валюты.Attribute.Активность"
    );
    let current = snapshot();
    assert!(!Arc::ptr_eq(&first[owner_path].1, &current[owner_path].1));
    assert!(Arc::ptr_eq(&first[child_path].1, &current[child_path].1));
    assert!(!compare("Новый заголовок").nearest);
    assert!(compare("Курсы").nearest);
}

#[test]
fn name_search_disagreeing_prefix_invalidates_pass() {
    let fixture = Fixture::new();
    let cache = stable();
    let path = fixture.source.join("Catalogs/Валюты.xml");
    write(
        &path,
        &owner("Валюты", "Catalog", "Валюты", &" ".repeat(10000)),
    );
    let builder = WorkspaceFindDirectoryBuilder::default();
    search(&builder, &fixture, &cache, "Валюты").unwrap();
    let old = Arc::clone(&cache.search_descriptors.lock().unwrap());
    fs::write(&path, fs::read(&path).unwrap()).unwrap();
    let other = builder.with_head_reader(Arc::new(|file, path| {
        let mut bytes = super::super::read_descriptor_head_prefix(file, path)?;
        if path == Path::new("Catalogs/Валюты.xml") {
            assert_eq!(bytes.len(), 8192);
            bytes[8191] = b'\n';
        }
        Ok(bytes)
    }));
    assert_eq!(
        search(&other, &fixture, &cache, "Валюты")
            .err()
            .unwrap()
            .code(),
        RefusalCode::ConcurrentChange
    );
    assert!(Arc::ptr_eq(&old, &cache.search_descriptors.lock().unwrap()));
}
#[test]
fn name_search_release_after_last_snapshot() {
    static PRIVATE: AtomicUsize = AtomicUsize::new(0);
    super::super::ranked_names::separate_budget(&PRIVATE);
    let _ordinary = OrdinaryReads::enter();
    use super::super::ranked_names::test_bytes;
    assert_eq!(test_bytes(), 0);
    let fixture = Fixture::new();
    let cache = stable();
    let builder = WorkspaceFindDirectoryBuilder::default();
    search(&builder, &fixture, &cache, "Валюты").unwrap();
    let old = Arc::clone(&cache.search_descriptors.lock().unwrap());
    let bytes = test_bytes();
    assert!(bytes > 0);
    search(&builder, &fixture, &cache, "Валюты").unwrap();
    assert_eq!(test_bytes(), bytes);
    write(
        &fixture.source.join("Catalogs/Валюты.xml"),
        &owner("Валюты", "Catalog", "Changed", ""),
    );
    search(&builder, &fixture, &cache, "Changed").unwrap();
    assert!(test_bytes() > bytes);
    drop(cache);
    assert_eq!(test_bytes(), bytes);
    drop(old);
    assert_eq!(test_bytes(), 0);
}

#[test]
fn name_search_cancellation_and_deadline_at_confirmation() {
    for warm in [false, true] {
        for cancel in [false, true] {
            let fixture = Fixture::new();
            let cache = stable();
            let mut b = WorkspaceFindDirectoryBuilder::default();
            if warm {
                search(&b, &fixture, &cache, "Валюты").unwrap();
                if replayable(&cache) {
                    b = b.with_head_reader(Arc::new(|_, _| panic!("expected replay")));
                }
            }
            let warm = warm && replayable(&cache);
            let previous = Arc::clone(&cache.search_descriptors.lock().unwrap());
            let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
            let s = LayoutFindSource::new("main", SourceSetKind::Configuration, &root)
                .with_registration_cache(cache.clone());
            let token = CancellationToken::new();
            let c = token.clone();
            let ran = Arc::new(AtomicUsize::new(0));
            let r = ran.clone();
            let probe = RetainedReadProbe::watch(&fixture.source);
            b.before_confirmation = Some(Box::new(move || {
                r.fetch_add(1, Ordering::SeqCst);
                if warm {
                    assert!(probe.take().is_empty(), "expected replay without listing")
                }
                if cancel {
                    c.cancel()
                } else {
                    std::thread::sleep(Duration::from_millis(300))
                }
            }));
            let result = b.search_names(
                &[s],
                NameRanker::new(FindRequest::new("Валюты").unwrap(), [], 20, None),
                ProviderDeadline::from_budget(Duration::from_millis(220)),
                &token,
            );
            assert_eq!(ran.load(Ordering::SeqCst), 1);
            assert_eq!(
                result.err().unwrap().code(),
                if cancel {
                    RefusalCode::Cancelled
                } else {
                    RefusalCode::DeadlineExceeded
                }
            );
            assert!(Arc::ptr_eq(
                &previous,
                &cache.search_descriptors.lock().unwrap()
            ));
        }
    }
}

#[test]
fn name_search_only_winner_installs_edges() {
    use unica_source_contract::read::{SourceObservation, WeakObservation};
    struct Edge(AtomicUsize);
    impl SourceObservation for Edge {
        fn check(&self) -> bool {
            true
        }
        fn children(&self, _: Vec<WeakObservation>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        fn release(&self) {}
    }
    let fixture = Fixture::new();
    let cache = stable();
    let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
    let source = LayoutFindSource::new("main", SourceSetKind::Configuration, &root)
        .with_registration_cache(cache);
    let edge = Arc::new(Edge(AtomicUsize::new(0)));
    let make = || {
        let mut w = super::super::NameWalk::begin(
            &source,
            ProviderDeadline::from_budget(Duration::from_secs(5)),
            &CancellationToken::new(),
        )
        .unwrap();
        w.stage_test_edge(edge.clone());
        w
    };
    let cancelled = make();
    let loser = make();
    let winner = make();
    drop(cancelled);
    assert_eq!(edge.0.load(Ordering::SeqCst), 0);
    winner.publish();
    assert_eq!(edge.0.load(Ordering::SeqCst), 1);
    loser.publish();
    assert_eq!(edge.0.load(Ordering::SeqCst), 1);
}

#[test]
fn name_search_publication_during_search_is_not_a_source_error() {
    let fixture = Fixture::new();
    let cache = stable();
    let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
    let publications = unica_workspace::project_history::NamePublications::default();
    let source = LayoutFindSource::new("main", SourceSetKind::Configuration, &root)
        .with_registration_cache(cache.clone())
        .with_publications(publications.clone());
    let run = |builder: &WorkspaceFindDirectoryBuilder| {
        builder
            .search_names(
                std::slice::from_ref(&source),
                NameRanker::new(FindRequest::new("Валюты").unwrap(), [], 20, None),
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap()
            .names
    };
    let ordinary = WorkspaceFindDirectoryBuilder::default();
    let reference = run(&ordinary);
    let loopback = publications.clone();
    let race = WorkspaceFindDirectoryBuilder {
        before_confirmation: Some(Box::new(move || loopback.notify_for_test(None))),
        ..WorkspaceFindDirectoryBuilder::default()
    };
    let slot = || cache.search_descriptors.lock().unwrap().clone();
    for _ in 0..2 {
        let prior = slot();
        assert_eq!(reference, run(&race));
        assert!(Arc::ptr_eq(&prior, &slot()));
    }
    let prior = slot();
    assert_eq!(reference, run(&ordinary));
    assert!(!Arc::ptr_eq(&prior, &slot()));
}

#[test]
fn name_search_directory_validations_and_publication_scope() {
    let mut baseline = None;
    for n in [1, 10, 32] {
        let fixture = Fixture::new();
        let cache = stable();
        let paths = (0..n)
            .map(|i| {
                let name = format!("Extra{i}");
                let path = fixture.source.join("Catalogs").join(format!("{name}.xml"));
                write(&path, &owner(&name, "Catalog", "Extra", ""));
                path
            })
            .collect::<Vec<_>>();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let publications = unica_workspace::project_history::NamePublications::default();
        let source = LayoutFindSource::new("main", SourceSetKind::Configuration, &root)
            .with_registration_cache(cache.clone())
            .with_publications(publications.clone());
        let probe = RetainedReadProbe::watch(&fixture.source);
        let count = Arc::new(AtomicUsize::new(0));
        let b = counting_builder(&count);
        let run = || {
            b.search_names(
                std::slice::from_ref(&source),
                NameRanker::new(FindRequest::new("Валюты").unwrap(), [], 20, None),
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap();
            (probe.take_validations(), count.swap(0, Ordering::Relaxed))
        };
        let cold = run();
        let warm = run();
        publications.notify_for_test(Some(&paths));
        let changed = run();
        publications.notify_for_test(Some(&paths[..1]));
        let one = run();
        publications.notify_for_test(None);
        let unknown = run();
        let checks = [cold.0, warm.0, changed.0, one.0, unknown.0];
        if warm.1 == 0 {
            assert_eq!(changed.1, n);
            assert_eq!(one.1, 1);
        }
        assert_eq!(cold.1, unknown.1);
        assert!(checks.iter().all(|n| *n > 0));
        assert_eq!(*baseline.get_or_insert(checks), checks);
    }
}

#[test]
fn name_search_published_xml_is_rechecked_before_returning() {
    let fixture = Fixture::new();
    let cache = stable();
    let notifications = unica_workspace::project_history::NamePublications::default();
    let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
    let item = fixture.source.join("Catalogs/Валюты.xml");
    let source = LayoutFindSource::new("main", SourceSetKind::Configuration, &root)
        .with_registration_cache(cache.clone())
        .with_publications(notifications.clone());
    let run = |b: &WorkspaceFindDirectoryBuilder| {
        b.search_names(
            std::slice::from_ref(&source),
            NameRanker::new(FindRequest::new("Валюты").unwrap(), [], 20, None),
            ProviderDeadline::from_budget(Duration::from_secs(7)),
            &CancellationToken::new(),
        )
    };
    let ordinary = WorkspaceFindDirectoryBuilder::default();
    run(&ordinary).unwrap();
    let ready = replayable(&cache);
    let probe = RetainedReadProbe::watch(&fixture.source);
    let before = cache.search_descriptors.lock().unwrap().clone();
    let overlap = WorkspaceFindDirectoryBuilder {
        before_confirmation: Some(Box::new(move || {
            notifications.notify_for_test(Some(std::slice::from_ref(&item)))
        })),
        ..WorkspaceFindDirectoryBuilder::default()
    };
    run(&overlap).unwrap();
    if ready {
        use unica_workspace::test_support::retained_read_probe::RetainedRead;
        assert!(probe
            .take()
            .iter()
            .any(|e| matches!(e,RetainedRead::Opened(p) if p.ends_with("Валюты.xml"))));
    }
    assert!(Arc::ptr_eq(
        &before,
        &cache.search_descriptors.lock().unwrap()
    ));
}

#[test]
fn name_search_probe_all_is_not_a_positive_family_listing() {
    let fixture = Fixture::new();
    let dir = paired_owner(&fixture, "Alpha");
    write(
        &dir.join("Forms/Bill.xml"),
        &owner("Bill", "Form", "Bill", ""),
    );
    let cache = stable();
    let build = WorkspaceFindDirectoryBuilder::default();
    super::super::ranked_names::PROBE_ALL.set(true);
    let first = search(&build, &fixture, &cache, "Bill").unwrap().names;
    assert_eq!(first.candidates[0].1.at(), "main:Catalog.Alpha.Form.Bill");
    assert_eq!(
        first,
        search(&build, &fixture, &cache, "Bill").unwrap().names
    );
    super::super::ranked_names::PROBE_ALL.set(false);
    write(
        &dir.join("Templates/NewTemplate.xml"),
        &owner("NewTemplate", "Template", "NewTemplate", ""),
    );
    assert_eq!(
        search(&build, &fixture, &cache, "NewTemplate")
            .unwrap()
            .names
            .candidates[0]
            .1
            .at(),
        "main:Catalog.Alpha.Template.NewTemplate"
    );
}

#[test]
fn name_search_checks_bytes_after_the_prefix_when_all_stamp_fields_match() {
    use super::super::ranked_names::PARSES;
    let _ordinary = OrdinaryReads::enter();
    let fixture = Fixture::new();
    let cache = stable();
    let builder = WorkspaceFindDirectoryBuilder::default();
    let relative = std::path::Path::new("Catalogs/Валюты.xml");
    let path = fixture.source.join(relative);
    let descriptor = |field: &str| {
        owner("Валюты","Catalog","Валюты",&format!(
        "{}<TabularSection><Properties><Name>Lines</Name></Properties><ChildObjects><Attribute><Properties><Name>{field}</Name></Properties></Attribute></ChildObjects></TabularSection>",
        " ".repeat(DESCRIPTOR_HEAD_BYTES)))
    };
    write(&path, &descriptor("OldField"));
    let find = |q| search(&builder, &fixture, &cache, q).unwrap().names;
    let first = find("OldField");
    assert!(first.candidates[0].1.at().ends_with(".OldField"));
    PARSES.set((0, 0));
    assert_eq!(find("OldField"), first);
    assert_eq!(PARSES.get(), (0, 0));
    let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
    let dir = root.retain_directory_child("Catalogs".as_ref()).unwrap();
    let file = || dir.retain_regular_child("Валюты.xml".as_ref()).unwrap();
    let id = file().identity();
    write(&path, &descriptor("NewField"));
    let updated = file();
    assert_eq!(updated.identity(), id);
    // Model equal timestamps deterministically, even on high-resolution volumes.
    // The sample and the parsed facts still come from the old contents.
    let mut slot = cache.search_descriptors.lock().unwrap();
    Arc::get_mut(&mut *slot)
        .unwrap()
        .match_stamp_for_test(relative, updated.stamp().unwrap());
    drop(slot);
    assert!(find("NewField").candidates[0].1.at().ends_with(".NewField"));
    assert_eq!(PARSES.get().1, 1);
    assert!(find("OldField")
        .candidates
        .iter()
        .all(|(_, d)| !d.at().ends_with(".OldField")));
}
