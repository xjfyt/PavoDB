mod common;
use common::*;
use pavodb_knowledge::*;

fn scope() -> SearchScope {
    SearchScope {
        view: view("guest", 20, 10),
        rules: RuleSet::rdfs(),
        model: "demo/v1".into(),
    }
}

fn query() -> Search {
    Search {
        vector: Some(vec![1., 0.]),
        top_k: 2,
        ..Default::default()
    }
}

fn setup() -> Result<Knowledge> {
    let mut source = Knowledge::memory("suppliers")?;
    let mut data = sample();
    for rev in &mut data.revisions {
        rev.body.as_mut().unwrap().vector = vec![1., 0.];
    }
    source.append(data, &Budget::default())?;
    Ok(source)
}

fn revoke(source: &mut Knowledge) -> Result<()> {
    let mut revoke = Batch::new("revoke", 11);
    revoke.access.push(grant("A", 2, false));
    source.append(revoke, &Budget::default())?;
    Ok(())
}

fn build(index: &mut RefreshIndex, source: &Knowledge) -> Result<()> {
    for phase in [
        RefreshPhase::Search,
        RefreshPhase::Infer,
        RefreshPhase::Communities,
        RefreshPhase::Ready,
    ] {
        let status = index.advance(source, None, 1, &Budget::default())?;
        assert_eq!(status.phase, phase);
        assert_eq!(status.ready, phase == RefreshPhase::Ready);
        assert_eq!(status.ready, status.coverage.is_some());
    }
    Ok(())
}

#[test]
fn same_dimension_does_not_allow_model_or_scope_reuse() -> Result<()> {
    let source = setup()?;
    let mut index = RefreshIndex::new(&source, scope())?;
    build(&mut index, &source)?;
    let b = Budget::default();
    let hits = index.search(&source, &scope(), &query(), &b)?;
    assert_eq!(hits, source.search_exact(&scope().view, &query(), &b)?);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].origin, origin("A"));
    let unknown = index.status(None, None)?;
    assert!(!unknown.ready && unknown.coverage.is_none());
    assert_eq!(unknown.phase, RefreshPhase::Unknown);
    for change in 0..5 {
        let mut other = scope();
        match change {
            0 => other.view.principal = "staff".into(),
            1 => other.view.valid_at += 1,
            2 => other.view.known_at += 1,
            3 => other.rules.enabled.clear(),
            _ => other.model = "demo/v2".into(),
        }
        assert_eq!(
            index
                .search(&source, &other, &query(), &b)
                .unwrap_err()
                .stage,
            "stale"
        );
        assert_eq!(
            index
                .search_exact(&source, &other, &query(), &b)
                .unwrap_err()
                .stage,
            "stale"
        );
        assert!(index.inference(&source, &other).is_err());
        assert!(index.communities(&source, &other).is_err());
    }
    let mut invalid = scope();
    invalid.model.clear();
    assert!(RefreshIndex::new(&source, invalid).is_err());
    assert!(index.advance(&source, None, 1, &b)?.ready);
    Ok(())
}

#[test]
fn published_search_meters_the_full_request_and_retries_at_the_exact_limit() -> Result<()> {
    let source = setup()?;
    let mut scope = scope();
    scope.view.principal = "staff".into();
    let mut index = RefreshIndex::new(&source, scope.clone())?;
    build(&mut index, &source)?;
    // Both tied documents are visible. Even when only the final hit exceeds
    // the limit, the caller must never receive a prefix or lose the cache.
    let expected = source.search_exact(&scope.view, &query(), &Budget::default())?;
    assert_eq!(expected.len(), 2);
    let ready = index.status(Some(&source), None)?;
    for ef in [None, Some(2), Some(64)] {
        let request = Search { ef, ..query() };
        let mut search = |budget: &Budget| match ef {
            None => index.search_exact(&source, &scope, &request, budget),
            Some(_) => index.search(&source, &scope, &request, budget),
        };
        let (metered, usage) = Budget::default().metered();
        assert_eq!(search(&metered)?, expected);
        let (steps, bytes) = usage.used();
        assert!(steps > 0 && bytes > 0);
        for (work, size) in [(steps - 1, bytes), (steps, bytes - 1)] {
            let error = search(&Budget::new(work, size)).unwrap_err();
            assert_eq!(error.stage, "budget");
        }
        assert_eq!(search(&Budget::new(steps, bytes))?, expected);
        assert_eq!(index.status(Some(&source), None)?, ready);
    }
    Ok(())
}

#[test]
fn revocation_evicts_partial_or_published_state_even_on_cancel() -> Result<()> {
    for steps in 0..=4 {
        let mut source = setup()?;
        let older = setup()?;
        let mut index = RefreshIndex::new(&source, scope())?;
        let b = Budget::default();
        for _ in 0..steps {
            index.advance(&source, None, 1, &b)?;
        }
        revoke(&mut source)?;
        let cancelled = Budget::default();
        cancelled.cancel();
        assert_eq!(
            index
                .advance(&source, None, 1, &cancelled)
                .unwrap_err()
                .stage,
            "cancelled"
        );
        assert_eq!(
            index
                .search(&older, &scope(), &query(), &b)
                .unwrap_err()
                .stage,
            "gap"
        );
        assert_eq!(
            index
                .search_exact(&older, &scope(), &query(), &b)
                .unwrap_err()
                .stage,
            "gap"
        );
        assert_eq!(
            index
                .search(&source, &scope(), &query(), &b)
                .unwrap_err()
                .stage,
            "stale"
        );
        assert!(index.inference(&source, &scope()).is_err());
        assert!(index.communities(&source, &scope()).is_err());
        assert_eq!(
            index
                .search_exact(&source, &scope(), &query(), &b)
                .unwrap_err()
                .stage,
            "stale"
        );
        build(&mut index, &source)?;
        assert!(index.search(&source, &scope(), &query(), &b)?.is_empty());
        assert!(
            index
                .search_exact(&source, &scope(), &query(), &b)?
                .is_empty()
        );
        assert!(index.inference(&source, &scope())?.conclusions.is_empty());
        assert!(index.communities(&source, &scope())?.is_empty());
    }
    Ok(())
}

#[test]
fn exact_request_observes_revocation_before_cancellation_or_option_checks() -> Result<()> {
    let mut source = setup()?;
    let old = setup()?;
    let mut index = RefreshIndex::new(&source, scope())?;
    build(&mut index, &source)?;
    revoke(&mut source)?;
    let cancelled = Budget::default();
    cancelled.cancel();
    let mut invalid = query();
    invalid.ef = Some(16);
    assert_eq!(
        index
            .search_exact(&source, &scope(), &invalid, &cancelled)
            .unwrap_err()
            .stage,
        "stale"
    );
    assert_eq!(
        index
            .search(&old, &scope(), &query(), &Budget::default())
            .unwrap_err()
            .stage,
        "gap"
    );
    assert_eq!(
        index.inference(&source, &scope()).unwrap_err().stage,
        "stale"
    );
    assert_eq!(
        index.communities(&source, &scope()).unwrap_err().stage,
        "stale"
    );
    Ok(())
}

#[test]
fn retry_retains_only_complete_phases() -> Result<()> {
    let source = setup()?;
    let mut index = RefreshIndex::new(&source, scope())?;
    for phase in [
        RefreshPhase::Project,
        RefreshPhase::Search,
        RefreshPhase::Infer,
        RefreshPhase::Communities,
    ] {
        assert_eq!(
            index
                .advance(&source, None, 1, &Budget::new(0, 0))
                .unwrap_err()
                .stage,
            "budget"
        );
        let status = index.status(Some(&source), None)?;
        assert_eq!(status.phase, phase);
        assert_eq!(
            status.projected_documents,
            (phase != RefreshPhase::Project).then_some(1)
        );
        assert!(
            index
                .search(&source, &scope(), &query(), &Budget::default())
                .is_err()
        );
        index.advance(&source, None, 1, &Budget::default())?;
    }
    assert!(index.status(Some(&source), None)?.ready);
    Ok(())
}

#[test]
fn replay_is_paged_and_cannot_publish_divergent_history() -> Result<()> {
    let mut source = setup()?;
    revoke(&mut source)?;
    let mut replica = Knowledge::memory("suppliers")?;
    let mut index = RefreshIndex::new(&source, scope())?;
    let b = Budget::default();
    for n in [0, 4097] {
        assert!(index.advance(&source, Some(&mut replica), n, &b).is_err());
    }
    assert_eq!(replica.head().seq, 0);
    let first = index.advance(&source, Some(&mut replica), 1, &b)?;
    assert_eq!(first.phase, RefreshPhase::Replay);
    assert_eq!(first.replica_lag, Some(1));
    assert_eq!(
        index
            .search(&source, &scope(), &query(), &b)
            .unwrap_err()
            .stage,
        "stale"
    );
    let mut index = RefreshIndex::new(&source, scope())?;
    let second = index.advance(&source, Some(&mut replica), 1, &b)?;
    assert_eq!(second.phase, RefreshPhase::Project);
    assert_eq!(second.replica_lag, Some(0));
    for _ in 0..4 {
        index.advance(&source, Some(&mut replica), 1, &b)?;
    }
    assert!(index.status(Some(&source), Some(&replica))?.ready);
    assert!(index.search(&source, &scope(), &query(), &b)?.is_empty());
    let mut fork = setup()?;
    let mut other = Batch::new("regrant", 11);
    other.access.push(grant("B", 2, true));
    fork.append(other, &b)?;
    assert_eq!(
        index
            .advance(&source, Some(&mut fork), 2, &b)
            .unwrap_err()
            .stage,
        "gap"
    );
    assert_eq!(
        index
            .search(&fork, &scope(), &query(), &b)
            .unwrap_err()
            .stage,
        "gap"
    );
    assert_eq!(
        index
            .search_exact(&fork, &scope(), &query(), &b)
            .unwrap_err()
            .stage,
        "gap"
    );
    Ok(())
}

#[test]
fn timing_is_per_work_unit_and_never_publishes_partial_search() -> Result<()> {
    let mut source = setup()?;
    let mut replica = Knowledge::memory("suppliers")?;
    let mut index = RefreshIndex::new(&source, scope())?;
    let b = Budget::default();
    for phase in [
        RefreshPhase::Replay,
        RefreshPhase::Project,
        RefreshPhase::Search,
        RefreshPhase::Infer,
        RefreshPhase::Communities,
        RefreshPhase::Ready,
    ] {
        let current = index.status(Some(&source), Some(&replica))?;
        assert_eq!(current.phase, phase);
        if !current.ready {
            assert_eq!(
                index
                    .search_exact(&source, &scope(), &query(), &b)
                    .unwrap_err()
                    .stage,
                "stale"
            );
            assert_eq!(
                index
                    .advance_with_timing(&source, Some(&mut replica), 1, &Budget::new(0, 0))
                    .unwrap_err()
                    .stage,
                "budget"
            );
            assert_eq!(index.status(Some(&source), Some(&replica))?, current);
        }
        let (after, t) = index.advance_with_timing(&source, Some(&mut replica), 1, &b)?;
        assert_eq!(t.phase, phase);
        assert_eq!(after, index.status(Some(&source), Some(&replica))?);
        assert_eq!(t.search.is_some(), phase == RefreshPhase::Search);
        assert_eq!(t.communities.is_some(), phase == RefreshPhase::Communities);
        assert_eq!(t.publish.is_some(), phase == RefreshPhase::Communities);
        if let Some(s) = t.search {
            assert!(s.extract + s.embeddings + s.lexical + s.hnsw + s.finalize <= t.elapsed);
        }
        if let Some(partition) = t.communities {
            assert!(partition + t.publish.unwrap() <= t.elapsed);
        }
    }
    assert_eq!(
        index.search_exact(&source, &scope(), &query(), &b)?,
        source.search_exact(&scope().view, &query(), &b)?
    );
    let mut indexed_only = query();
    indexed_only.ef = Some(16);
    assert!(
        index
            .search_exact(&source, &scope(), &indexed_only, &b)
            .is_err()
    );
    assert_eq!(
        index
            .search_exact(&source, &scope(), &query(), &Budget::new(0, 0))
            .unwrap_err()
            .stage,
        "budget"
    );
    revoke(&mut source)?;
    let cancelled = Budget::default();
    cancelled.cancel();
    assert_eq!(
        index
            .advance_with_timing(&source, Some(&mut replica), 1, &cancelled)
            .unwrap_err()
            .stage,
        "cancelled"
    );
    assert_eq!(
        index
            .search_exact(&source, &scope(), &query(), &b)
            .unwrap_err()
            .stage,
        "stale"
    );
    Ok(())
}
