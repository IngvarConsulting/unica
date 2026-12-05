use super::*;

fn selection(root: &StateDirectory, digit: char) -> Selection {
    Selection {
        origin: Origin {
            core: digit.to_string().repeat(64).parse().unwrap(),
            provider: root.identity().stable_bytes(),
            source: FileIdentity::from_observation(7, 11).stable_bytes(),
            generation: Uuid::new_v4(),
        },
        digest: ArtifactSha256::from_sha256([1; 32]),
    }
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn an_index_with_an_ambiguous_task_missing_generation_or_foreign_provider_is_closed() {
    let temp = tempfile::tempdir().unwrap();
    let provider = StateDirectory::open(&temp.path().canonicalize().unwrap()).unwrap();
    let first = selection(&provider, '1');
    let generation = first.origin.generation;
    assert_eq!(
        first.origin.fence_request().source_identity,
        FileIdentity::from_observation(7, 11)
    );
    let second = selection(&provider, '2');
    let task = TaskId::new();
    let other = second.origin.generation;
    let mut index = Index {
        archives: vec![first, second],
        routes: vec![Route {
            task,
            generation,
            conflict: None,
        }],
    };
    index.validate(&provider).unwrap();
    assert_eq!(
        index.lookup(task).unwrap().unwrap().origin.generation,
        generation
    );
    assert!(index.lookup(TaskId::new()).unwrap().is_none());
    index.routes.push(Route {
        task,
        generation: other,
        conflict: None,
    });
    assert!(index.validate(&provider).is_err());
    index.routes.pop();
    index.routes[0].generation = Uuid::new_v4();
    assert!(index.validate(&provider).is_err());
    index.routes[0].generation = generation;
    index.archives[0].origin.provider[0] ^= 1;
    assert!(index.validate(&provider).is_err());
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn a_route_in_another_archive_waits_for_the_expected_origin_before_opening_the_payload() {
    let temp = tempfile::tempdir().unwrap();
    let provider = StateDirectory::open(&temp.path().canonicalize().unwrap()).unwrap();
    let vault_dir = state_fs::create_state_directory_child(
        &provider.open_retained_handle().unwrap(),
        OsStr::new("vault"),
    )
    .unwrap();
    let vault = provider
        .retain_directory_child(OsStr::new("vault"))
        .unwrap();
    let first = selection(&provider, '1');
    let expected = selection(&provider, '2').origin.core;
    let task = TaskId::new();
    let generation = first.origin.generation;
    let index = Index {
        archives: vec![first],
        routes: vec![Route {
            task,
            generation,
            conflict: None,
        }],
    };
    let mut file =
        state_fs::create_state_file_child(&vault_dir, OsStr::new("index-v1.json")).unwrap();
    serde_json::to_writer(&mut file, &index).unwrap();
    drop(file);
    let cutoff = Instant::now() + std::time::Duration::from_secs(5);
    for id in [task, TaskId::new()] {
        assert!(matches!(
            read_current_result(&provider, &vault, id, "workspace", cutoff, Some(&expected)),
            Ok(Lookup::AwaitPredecessor)
        ));
    }
    assert!(matches!(
        read_current_result(&provider, &vault, TaskId::new(), "workspace", cutoff, None),
        Ok(Lookup::Missing)
    ));
}
