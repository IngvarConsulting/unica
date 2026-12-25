use super::*;
use crate::infrastructure::v13_large_configuration::RegistrationCache;

const MODULE: &str = "main:CommonModule.РеактивныйСервер";

/// A batch keeps the full overlay path and cannot prove an owner through
/// a directory that was replaced during the scan.
/// rule: INV.SOURCE.RETAINED-LOGICAL-PUBLICATION
#[test]
fn descriptor_batch_checks_the_original_directory_and_open_buffers() {
    use unica_workspace::documents::{DocumentOverlay, DocumentText};

    let fixture = RealReaderFixture::new();
    let artifacts = Arc::new(RegistrationCache::default());
    let overlay = DocumentOverlay::default();
    overlay
        .put(
            "editor",
            "main",
            std::path::Path::new("Catalogs/Draft.xml"),
            DocumentText {
                version: 1,
                text: Arc::from("editor"),
            },
        )
        .unwrap();
    let read = operation(&fixture, &artifacts)
        .with_documents(overlay.session_documents("editor", "main").unwrap());
    let batch = read.descriptor_batch();
    let slot = std::sync::Mutex::new(());
    let get = |at| {
        let xml = batch
            .inspect(
                &MetadataAddress::parse_logical(at).unwrap(),
                &slot,
                || Ok(()),
                |bytes| {
                    assert!(matches!(
                        slot.try_lock(),
                        Err(std::sync::TryLockError::WouldBlock)
                    ));
                    bytes.to_vec()
                },
            )
            .unwrap();
        assert!(slot.try_lock().is_ok());
        xml
    };
    for at in ["Catalog.Items", "Catalog.Draft"] {
        let error = batch
            .inspect(
                &MetadataAddress::parse_logical(at).unwrap(),
                &slot,
                || {
                    if slot.try_lock().is_err() {
                        return Err(ViewError::new(
                            RefusalCode::Cancelled,
                            "cancelled after waiting",
                        ));
                    }
                    Ok(())
                },
                |_| (),
            )
            .unwrap_err();
        assert_eq!(error.code(), RefusalCode::Cancelled);
        assert!(slot.try_lock().is_ok());
    }
    let catalogs = fixture.source.join("Catalogs");
    assert_eq!(
        get("Catalog.Items"),
        fs::read(catalogs.join("Items.xml")).unwrap()
    );
    assert_eq!(get("Catalog.Draft"), b"editor");
    assert_eq!(
        get("CommonModule.РеактивныйСервер"),
        fs::read(fixture.source.join("CommonModules/РеактивныйСервер.xml")).unwrap()
    );
    batch.validate().unwrap();
    fs::rename(&catalogs, fixture.source.join("OriginalCatalogs")).unwrap();
    fs::create_dir(&catalogs).unwrap();
    assert!(batch.validate().is_err());
}

/// Reading a file from the root after a transient failure does not prove
/// that the entire pass saw one directory.
/// rule: INV.SOURCE.RETAINED-LOGICAL-PUBLICATION
#[test]
fn descriptor_batch_cannot_validate_a_failed_directory_binding() {
    let fixture = RealReaderFixture::new();
    let artifacts = Arc::new(RegistrationCache::default());
    let read = operation(&fixture, &artifacts);
    let at = MetadataAddress::parse_logical("Catalog.Items").unwrap();
    let slot = std::sync::Mutex::new(());
    let batch = read.descriptor_batch();
    let catalogs = fixture.source.join("Catalogs");
    let saved = fixture.source.join("OriginalCatalogs");
    fs::rename(&catalogs, &saved).unwrap();
    assert!(batch.inspect(&at, &slot, || Ok(()), |_| ()).is_err());
    fs::rename(&saved, &catalogs).unwrap();
    batch.inspect(&at, &slot, || Ok(()), |_| ()).unwrap();
    assert!(batch.validate().is_err());

    let fresh = read.descriptor_batch();
    fresh.inspect(&at, &slot, || Ok(()), |_| ()).unwrap();
    fresh.validate().unwrap();
}

/// A filtered batch is an optimization, never proof of an absent file.
/// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
#[test]
fn a_name_outside_the_descriptor_batch_keeps_the_per_file_fallback() {
    let fixture = RealReaderFixture::new();
    let artifacts = Arc::new(RegistrationCache::default());
    let read = operation(&fixture, &artifacts);
    read.stamp_descriptors_by_directory();
    assert!(read
        .descriptor_stamp(std::path::Path::new("Catalogs/Items.xml"))
        .is_some());
    let relative = std::path::Path::new("Catalogs/Fallback.XML");
    write(
        &fixture.source.join(relative),
        "late file outside the filtered batch",
    );
    let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
    assert_eq!(
        read.descriptor_stamp(relative),
        root.relative_file_stamp(relative).unwrap()
    );
    assert!(read.descriptor_stamp(relative).is_some());
}

/// One operation of the actor: a read authority over the fixture sharing the
/// actor's retained artifacts.
fn operation(
    fixture: &RealReaderFixture,
    artifacts: &Arc<RegistrationCache>,
) -> ProviderReadAuthority {
    ProviderReadAuthority::new(
        "main",
        "actor-fixture-main",
        SourceSetKind::Configuration,
        Arc::new(unica_workspace::read::open_source_directory(&fixture.source).unwrap()),
    )
    .with_artifacts(Arc::clone(artifacts))
}

/// Rewrites `path` in the next clock step and restores its modification
/// time, as a tool that preserves timestamps would: only the change time and
/// the content tell the edit apart.
fn rewrite_keeping_mtime(path: &std::path::Path, text: &str) {
    let modified = fs::metadata(path).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    fs::write(path, text).unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
}

fn synonym_of(
    fixture: &RealReaderFixture,
    artifacts: &Arc<RegistrationCache>,
) -> Option<serde_json::Value> {
    operation(fixture, artifacts)
        .object_synonym(&QualifiedAddress::parse(MODULE).unwrap())
        .unwrap()
        .0
}

/// Changes the catalog's code length from 11 to 12: other content, the same
/// length. With the modification time restored only the change time tells
/// the edit apart.
fn same_length_edit(text: &str) -> String {
    text.replacen(
        "<CodeLength>11</CodeLength>",
        "<CodeLength>12</CodeLength>",
        1,
    )
}

/// A descriptor proven by one operation is not read again by the next one
/// while its stamp holds; an edit of the same length is read again even with
/// its modification time restored. Both ways of taking the stamp are checked:
/// the file's own and the pass over its kind directory of a branch read.
/// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
#[test]
fn owner_proof_is_retained_across_operations_until_the_descriptor_changes() {
    for by_directory in [false, true] {
        let fixture = RealReaderFixture::new();
        let artifacts = Arc::new(RegistrationCache::with_settle_window_for_test(
            std::time::Duration::ZERO,
        ));
        let target = MetadataAddress::parse_logical("Catalog.Items").unwrap();
        let reads = || {
            let read = operation(&fixture, &artifacts);
            if by_directory {
                read.stamp_descriptors_by_directory();
            }
            let evidence = read
                .metadata_owner_evidence(&target, &mut || Ok(()))
                .unwrap();
            assert_eq!(evidence.artifact_name(), Some("Items"));
            read.metadata_descriptor_read_count("Catalog.Items")
        };

        assert_eq!(reads(), 1, "by_directory={by_directory}");
        assert_eq!(
            reads(),
            0,
            "an unchanged descriptor must come from the retained proof (by_directory={by_directory})"
        );
        let descriptor = fixture.source.join("Catalogs/Items.xml");
        let text = fs::read_to_string(&descriptor).unwrap();
        let edited = same_length_edit(&text);
        assert_ne!(edited, text);
        assert_eq!(edited.len(), text.len());
        rewrite_keeping_mtime(&descriptor, &edited);
        assert_eq!(
            reads(),
            1,
            "a rewritten descriptor must be proven again (by_directory={by_directory})"
        );
    }
}

/// A retained proof is kept only under a settled stamp: a descriptor younger
/// than the settle window is read by every operation.
/// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
#[test]
fn an_unsettled_descriptor_is_proven_by_every_operation() {
    let fixture = RealReaderFixture::new();
    let artifacts = Arc::new(RegistrationCache::with_settle_window_for_test(
        std::time::Duration::from_secs(3600),
    ));
    let target = MetadataAddress::parse_logical("Catalog.Items").unwrap();
    for _ in 0..2 {
        let read = operation(&fixture, &artifacts);
        read.metadata_owner_evidence(&target, &mut || Ok(()))
            .unwrap();
        assert_eq!(read.metadata_descriptor_read_count("Catalog.Items"), 1);
    }
}

/// The synonym of a common module is retained with its proof, and an edited
/// synonym reaches the next operation.
/// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
#[test]
fn common_module_synonym_is_retained_until_its_descriptor_changes() {
    let fixture = RealReaderFixture::new();
    let artifacts = Arc::new(RegistrationCache::with_settle_window_for_test(
        std::time::Duration::ZERO,
    ));
    let before = synonym_of(&fixture, &artifacts).expect("the fixture names a synonym");
    let descriptor = fixture.source.join("CommonModules/РеактивныйСервер.xml");
    let reads = |artifacts: &Arc<RegistrationCache>| {
        let read = operation(&fixture, artifacts);
        read.object_synonym(&QualifiedAddress::parse(MODULE).unwrap())
            .unwrap();
        read.metadata_descriptor_read_count("CommonModule.РеактивныйСервер")
    };
    assert_eq!(
        reads(&artifacts),
        0,
        "an unchanged synonym must be retained"
    );

    // The same synonym reversed: other content of the same length.
    let before_text = unica_metadata::parse_nstr(before.as_str().unwrap())
        .unwrap()
        .remove(0)
        .content;
    let reversed: String = before_text.chars().rev().collect();
    assert_ne!(
        reversed, before_text,
        "the fixture synonym must not be a palindrome"
    );
    let text = fs::read_to_string(&descriptor).unwrap();
    let edited = text.replacen(
        &format!("<v8:content>{before_text}</v8:content>"),
        &format!("<v8:content>{reversed}</v8:content>"),
        1,
    );
    assert_ne!(edited, text);
    assert_eq!(edited.len(), text.len());
    rewrite_keeping_mtime(&descriptor, &edited);
    let after = synonym_of(&fixture, &artifacts);
    assert_eq!(after, Some(json!(format!("ru = '{reversed}'"))));
}

/// After the first read of a set the actor proves its top-level descriptors
/// in the background, so the next operation reads none of them.
/// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
#[test]
fn background_warmup_retains_top_level_descriptors_for_the_next_operation() {
    let fixture = RealReaderFixture::new();
    let artifacts = Arc::new(RegistrationCache::with_settle_window_for_test(
        std::time::Duration::ZERO,
    ));
    artifacts.allow_owner_warmup_for_test();
    operation(&fixture, &artifacts).start_owner_warmup();
    let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
    let retained = |relative: &str, synonym: bool| {
        let relative = Path::new(relative);
        let Some(stamp) = root.relative_file_stamp(relative).unwrap() else {
            return false;
        };
        if synonym {
            artifacts
                .retained_object_synonym(relative, &stamp)
                .is_some()
        } else {
            artifacts
                .retained_owner_evidence(relative, &stamp)
                .is_some()
        }
    };
    // Only the warm-up reads here: the test inspects the retained records
    // without proving anything itself.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !(retained("Catalogs/Items.xml", false)
        && retained("CommonModules/РеактивныйСервер.xml", false)
        && retained("CommonModules/РеактивныйСервер.xml", true))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the warm-up did not retain the top-level descriptors"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let target = MetadataAddress::parse_logical("Catalog.Items").unwrap();
    let next = operation(&fixture, &artifacts);
    next.metadata_owner_evidence(&target, &mut || Ok(()))
        .unwrap();
    assert_eq!(next.metadata_descriptor_read_count("Catalog.Items"), 0);
}

/// The retained synonym is the one the descriptor states, not its compact
/// form: a long synonym named by a limit in a branch row is still read whole
/// through its property from the same retained record.
/// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
#[test]
fn a_retained_long_synonym_is_still_read_whole() {
    let fixture = RealReaderFixture::new();
    let artifacts = Arc::new(RegistrationCache::with_settle_window_for_test(
        std::time::Duration::ZERO,
    ));
    let descriptor = fixture.source.join("CommonModules/РеактивныйСервер.xml");
    let text = fs::read_to_string(&descriptor).unwrap();
    let start = text.find("<Synonym>").unwrap();
    let end = text.find("</Synonym>").unwrap() + "</Synonym>".len();
    let long = "Сервер".repeat(1_000);
    fs::write(
        &descriptor,
        format!(
            "{}<Synonym><v8:item><v8:lang>ru</v8:lang><v8:content>{long}</v8:content></v8:item></Synonym>{}",
            &text[..start],
            &text[end..]
        ),
    )
    .unwrap();
    let at = QualifiedAddress::parse(MODULE).unwrap();

    let (compact, limits) = operation(&fixture, &artifacts).object_synonym(&at).unwrap();
    assert_eq!(compact, None);
    assert_eq!(limits.len(), 1, "{limits:?}");

    let whole = crate::infrastructure::v13_read_projection::with_whole_prop("synonym", || {
        operation(&fixture, &artifacts).object_synonym(&at).unwrap()
    });
    let fresh = Arc::new(RegistrationCache::default());
    let expected = crate::infrastructure::v13_read_projection::with_whole_prop("synonym", || {
        operation(&fixture, &fresh).object_synonym(&at).unwrap()
    });
    assert!(
        expected
            .0
            .as_ref()
            .and_then(|value| value.as_str())
            .is_some_and(|value| value.len() > 4096),
        "{expected:?}"
    );
    assert_eq!(whole, expected);
}
