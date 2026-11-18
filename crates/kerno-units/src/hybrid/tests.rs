//! Tests of hybrid retrieval over the emulated engine and a simulated disk, so
//! they run wherever the suite does (the real-disk engine refuses
//! `Durability::Sync` on platforms without a verified fsync). Vectors come from
//! `HashingProvider`: deterministic, so the rankings below are exact.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use kerno_core::contract::Options;
use kerno_testkit::emulated::Emulated;
use kerno_testkit::reference::LogEngine;
use kerno_testkit::vfs::SimVfs;

use super::*;
use crate::ann::{AnnConfig, AnnMetric};
use crate::clock::{CounterIds, FixedClock};
use crate::db::{ChangeMeta, NewUnit, UnitConfig};
use crate::derived_stale::DerivedDb;
use crate::embed::{EmbeddingProvider, HashingProvider, METHOD, METHOD_VERSION};
use crate::fingerprint::FingerprintKey;
use crate::types::{RelationProvenance, Timestamp};
use crate::vector_store::VectorRecipe;

type Eng = Emulated<LogEngine>;
type Ann = AnnIndex<Eng>;

const DIM: usize = 64;

const DOCS: [&str; 6] = [
    "rust embedded database engine",
    "python web framework tutorial",
    "cooking pasta with tomato sauce",
    "growing tomato plants in the garden",
    "telescope astronomy observations",
    "medieval poetry anthology",
];

/// Units 0..4 are embedded; the last two are not, so only the relations of
/// unit 0 can bring them into an answer.
struct Fx {
    db: DerivedDb<Eng>,
    ann: Ann,
    ids: Vec<UnitId>,
}

fn provider() -> HashingProvider {
    HashingProvider::new(DIM).unwrap()
}

fn vector_of(text: &str) -> Vec<f32> {
    provider().embed(&[text]).unwrap().remove(0)
}

fn fixture() -> Fx {
    let disk = SimVfs::new(3);
    let mut cfg = UnitConfig::with_sources(Arc::new(FixedClock::new(Timestamp(1))), Arc::new(CounterIds::new(1)));
    cfg.engine = Options::small_for_tests();
    let unit_db = UnitDb::<Eng>::open(disk.as_vfs(), Path::new("db"), &cfg).unwrap();
    unit_db.set_embedding_provider(Arc::new(provider()));
    let db = DerivedDb::open_persisted(unit_db).unwrap().0;

    let mut cs = db.begin_changeset(ChangeMeta::default()).unwrap();
    let ids: Vec<UnitId> = DOCS
        .iter()
        .map(|d| {
            let unit = NewUnit {
                unit_type: "doc".into(),
                schema_version: 1,
                metadata: vec![],
                payload: d.as_bytes().to_vec(),
            };
            cs.create(unit).unwrap()
        })
        .collect();
    cs.create_relation(ids[0], ids[4], "cites", RelationProvenance::Declared).unwrap();
    cs.create_relation(ids[0], ids[5], "mentions", RelationProvenance::Declared).unwrap();
    cs.commit().unwrap();

    db.embed_units(&ids[..4], ChangeMeta::default()).unwrap();
    let mut ann =
        Ann::open(disk.as_vfs(), Path::new("ann"), &Options::small_for_tests(), AnnConfig::new(DIM, AnnMetric::Cosine))
            .unwrap();
    let recipe = VectorRecipe {
        method: METHOD.into(),
        version: METHOD_VERSION,
        profile: HashingProvider::PROFILE.into(),
        params: BTreeMap::from([("dim".to_owned(), DIM.to_string())]),
    };
    assert_eq!(db.sync_ann(&mut ann, &recipe).unwrap().added, 4);
    Fx { db, ann, ids }
}

fn units(o: &HybridOutcome) -> Vec<UnitId> {
    o.hits.iter().map(|h| h.unit).collect()
}

fn hit(o: &HybridOutcome, unit: UnitId) -> HybridHit {
    *o.hits.iter().find(|h| h.unit == unit).expect("the unit is a hit")
}

fn signal(plans: &[SignalPlan], s: Signal) -> SignalPlan {
    *plans.iter().find(|p| p.signal == s).unwrap()
}

fn key() -> FingerprintKey {
    FingerprintKey::from_bytes([9; 32])
}

#[test]
fn text_only_ranks_by_bm25_and_the_plan_says_the_rest_was_skipped() {
    let f = fixture();
    let q = HybridQuery::new("tomato", 10);
    let o = f.db.db.hybrid_query::<Eng>(&q, None).unwrap();
    let direct: Vec<UnitId> = f.db.db.search_text("tomato", 10).unwrap().iter().map(|h| h.unit).collect();
    assert_eq!(units(&o), direct);
    assert_eq!(o.hits.len(), 2);
    for (i, h) in o.hits.iter().enumerate() {
        let t = h.text.unwrap();
        assert_eq!(t.rank, i + 1);
        assert_eq!(h.score, t.rrf);
        assert_eq!(t.rrf, 1.0 / (RRF_K + t.rank as f64));
        assert!(h.vector.is_none() && h.graph.is_none());
    }
    assert_eq!(signal(&o.signals, Signal::Text).state, SignalState::Used);
    assert_eq!(signal(&o.signals, Signal::Text).candidates, 2);
    assert_eq!(signal(&o.signals, Signal::Vector).state, SignalState::Skipped(SkipReason::NoVectorIndex));
    assert_eq!(signal(&o.signals, Signal::Graph).state, SignalState::Skipped(SkipReason::NoExpansion));
    assert_eq!(o.graph_path, None);
}

#[test]
fn the_three_signals_fuse_and_each_hit_says_which_found_it() {
    let f = fixture();
    let q = HybridQuery { depth: 1, ..HybridQuery::new("rust database", 10) };
    // No vector given: the registered provider embeds the text.
    let o = f.db.db.hybrid_query(&q, Some(&f.ann)).unwrap();
    let [a, b, _, _, e, g] = f.ids[..] else { unreachable!() };

    assert_eq!(o.hits[0].unit, a, "found by text and by meaning");
    let top = o.hits[0];
    let (t, v) = (top.text.unwrap(), top.vector.unwrap());
    assert_eq!((t.rank, v.rank), (1, 1));
    assert!(t.raw > 0.0, "a BM25 score");
    assert!(v.raw < 1.0, "a cosine distance to a near vector");
    assert!(top.graph.is_none(), "a seed is not a graph candidate");
    assert_eq!(top.score, t.rrf + v.rrf);
    assert_eq!(top.score, 2.0 / (RRF_K + 1.0));

    // 4 and 5 are in no index of text or meaning: only the relations of 0 reach them.
    for unit in [e, g] {
        let h = hit(&o, unit);
        assert!(h.text.is_none() && h.vector.is_none());
        let s = h.graph.unwrap();
        assert_eq!(s.raw, 1.0, "one hop");
        assert_eq!(h.score, s.rrf);
    }
    // The hashing embedding only compares tokens, so unit 1 shares none with the
    // query and ranks last of the four embedded units.
    assert_eq!(o.hits[1].unit, e, "graph rank 1 beats every vector rank 2 or lower");
    assert_eq!(hit(&o, b).vector.unwrap().rank, 4);
    assert_eq!(signal(&o.signals, Signal::Vector).candidates, 4);
    assert_eq!(signal(&o.signals, Signal::Graph).candidates, 2);
    assert!(o.graph_path.is_some());
    assert!(o.hits.windows(2).all(|w| w[0].score >= w[1].score), "best first");
}

#[test]
fn the_score_is_the_weighted_sum_of_reciprocal_ranks() {
    let f = fixture();
    let weights = HybridWeights { text: 2.0, vector: 0.5, graph: 0.0 };
    let q = HybridQuery {
        vector: Some(vector_of("python web framework")),
        weights,
        depth: 2,
        ..HybridQuery::new("tomato", 10)
    };
    let o = f.db.db.hybrid_query(&q, Some(&f.ann)).unwrap();
    assert!(o.hits.len() >= 4);
    for h in &o.hits {
        let t = h.text.map_or(0.0, |s| 2.0 / (RRF_K + s.rank as f64));
        let v = h.vector.map_or(0.0, |s| 0.5 / (RRF_K + s.rank as f64));
        assert!((h.score - (t + v)).abs() < 1e-12);
        assert!(h.graph.is_none());
    }
    assert_eq!(signal(&o.signals, Signal::Graph).state, SignalState::Skipped(SkipReason::ZeroWeight));
}

#[test]
fn weights_decide_which_signal_leads() {
    let f = fixture();
    let by = |weights| {
        let q =
            HybridQuery { vector: Some(vector_of("python web framework")), weights, ..HybridQuery::new("tomato", 10) };
        f.db.db.hybrid_query(&q, Some(&f.ann)).unwrap()
    };
    let text_only = by(HybridWeights { text: 1.0, vector: 0.0, graph: 0.0 });
    let vector_only = by(HybridWeights { text: 0.0, vector: 1.0, graph: 0.0 });
    assert_eq!(units(&text_only).len(), 2);
    assert!(units(&text_only).iter().all(|u| *u == f.ids[2] || *u == f.ids[3]));
    assert_eq!(vector_only.hits[0].unit, f.ids[1], "the unit nearest to the vector");
    assert_eq!(signal(&vector_only.signals, Signal::Text).state, SignalState::Skipped(SkipReason::ZeroWeight));
    assert!(vector_only.hits.iter().all(|h| h.text.is_none()));
}

#[test]
fn relation_filters_and_direction_pick_the_graph_neighbours() {
    let f = fixture();
    let [_, _, _, _, e, g] = f.ids[..] else { unreachable!() };
    let by = |types: Option<&[&str]>, direction| {
        let q = HybridQuery {
            relation_types: types.map(|t| t.iter().map(|s| (*s).to_owned()).collect()),
            direction,
            depth: 1,
            ..HybridQuery::new("rust database", 10)
        };
        let o = f.db.db.hybrid_query(&q, Some(&f.ann)).unwrap();
        o.hits.iter().filter(|h| h.graph.is_some()).map(|h| h.unit).collect::<Vec<_>>()
    };
    assert_eq!(by(Some(&["cites"]), AssocDirection::Both), [e]);
    assert_eq!(by(Some(&["mentions"]), AssocDirection::Both), [g]);
    assert_eq!(by(None, AssocDirection::Both), [e, g]);
    assert!(by(None, AssocDirection::In).is_empty(), "nothing points at the seeds");
    assert_eq!(by(None, AssocDirection::Out), [e, g]);
}

#[test]
fn a_vector_index_lagging_the_database_cannot_return_a_deleted_unit() {
    let f = fixture();
    let b = f.ids[1];
    let q = HybridQuery { vector: Some(vector_of("python web framework")), ..HybridQuery::new("tomato", 10) };
    assert!(units(&f.db.db.hybrid_query(&q, Some(&f.ann)).unwrap()).contains(&b));

    let mut cs = f.db.begin_changeset(ChangeMeta::default()).unwrap();
    cs.delete(b, None).unwrap();
    cs.commit().unwrap();
    assert!(f.ann.contains(&b), "the index was not synced");
    let o = f.db.db.hybrid_query(&q, Some(&f.ann)).unwrap();
    assert!(!units(&o).contains(&b));
    assert_eq!(signal(&o.signals, Signal::Vector).candidates, 3);
}

#[test]
fn a_snapshot_without_a_query_vector_skips_the_vector_signal_and_no_seed_skips_the_graph() {
    let f = fixture();
    let q = HybridQuery { depth: 1, ..HybridQuery::new("zzzz", 5) };
    let o = f.db.db.snapshot().unwrap().hybrid_query(&q, Some(&f.ann)).unwrap();
    assert!(o.hits.is_empty());
    assert_eq!(signal(&o.signals, Signal::Text).state, SignalState::Used, "it ran and found nothing");
    assert_eq!(signal(&o.signals, Signal::Text).candidates, 0);
    assert_eq!(signal(&o.signals, Signal::Vector).state, SignalState::Skipped(SkipReason::NoQueryVector));
    assert_eq!(signal(&o.signals, Signal::Graph).state, SignalState::Skipped(SkipReason::NoSeeds));
}

#[test]
fn the_provider_embeds_the_text_only_when_the_vector_signal_can_use_it() {
    let f = fixture();
    let q = HybridQuery::new("rust database", 10);
    let used = |o: &HybridOutcome| signal(&o.signals, Signal::Vector).state;
    assert_eq!(used(&f.db.db.hybrid_query(&q, Some(&f.ann)).unwrap()), SignalState::Used);
    assert_eq!(used(&f.db.db.hybrid_query::<Eng>(&q, None).unwrap()), SignalState::Skipped(SkipReason::NoVectorIndex));
    // The same answer as passing the embedding by hand.
    let by_hand = HybridQuery { vector: Some(vector_of("rust database")), ..q.clone() };
    assert_eq!(f.db.db.hybrid_query(&q, Some(&f.ann)).unwrap(), f.db.db.hybrid_query(&by_hand, Some(&f.ann)).unwrap());
    // A vector of another dimension is the index's refusal, not a silent skip.
    let wrong = HybridQuery { vector: Some(vec![1.0; DIM + 1]), ..q };
    assert!(matches!(f.db.db.hybrid_query(&wrong, Some(&f.ann)), Err(HybridError::Unit(_))));
}

#[test]
fn explain_shows_every_signal_and_the_plan_of_the_graph_expansion() {
    let f = fixture();
    let q = HybridQuery { depth: 2, ..HybridQuery::new("rust database", 10) };
    let o = f.db.db.hybrid_query(&q, Some(&f.ann)).unwrap();
    let plan = f.db.db.explain_hybrid(&key(), &q, Some(&f.ann)).unwrap();

    assert_eq!(plan.signals(), o.signals);
    assert_eq!(plan.rrf_k(), RRF_K);
    assert_eq!(plan.signals().iter().map(|s| s.signal).collect::<Vec<_>>(), Signal::ALL);
    let graph = plan.graph().expect("the graph ran");
    let paths: Vec<PlanPath> = graph.candidates().iter().map(|c| c.path).collect();
    assert_eq!(paths, PlanPath::candidates_of(crate::fingerprint::QueryKind::Associative));
    assert_eq!(Some(graph.chosen().path), o.graph_path, "the path the query took is the one explained");

    let no_graph = f.db.db.explain_hybrid(&key(), &HybridQuery::new("tomato", 3), Some(&f.ann)).unwrap();
    assert!(no_graph.graph().is_none());
    assert_eq!(signal(no_graph.signals(), Signal::Graph).state, SignalState::Skipped(SkipReason::NoExpansion));
}

#[test]
fn invalid_queries_are_rejected_before_anything_runs() {
    let f = fixture();
    let ok = HybridQuery::new("rust", 5);
    let cases = [
        (HybridQuery::new("  ", 5), HybridQueryError::NothingToSearch),
        (HybridQuery { vector: Some(vec![]), ..ok.clone() }, HybridQueryError::BadVector),
        (HybridQuery { vector: Some(vec![f32::NAN]), ..ok.clone() }, HybridQueryError::BadVector),
        (HybridQuery::new("rust", 0), HybridQueryError::LimitOutOfRange { limit: 0 }),
        (
            HybridQuery::new("rust", MAX_ASSOC_LIMIT + 1),
            HybridQueryError::LimitOutOfRange { limit: MAX_ASSOC_LIMIT + 1 },
        ),
        (
            HybridQuery { depth: MAX_ASSOC_DEPTH + 1, ..ok.clone() },
            HybridQueryError::DepthOutOfRange { depth: MAX_ASSOC_DEPTH + 1 },
        ),
        (HybridQuery { relation_types: Some(BTreeSet::new()), ..ok.clone() }, HybridQueryError::EmptyRelationTypes),
        (
            HybridQuery { weights: HybridWeights { text: -1.0, ..HybridWeights::default() }, ..ok.clone() },
            HybridQueryError::BadWeight { signal: Signal::Text },
        ),
        (
            HybridQuery { weights: HybridWeights { graph: f64::INFINITY, ..HybridWeights::default() }, ..ok.clone() },
            HybridQueryError::BadWeight { signal: Signal::Graph },
        ),
        (
            HybridQuery { weights: HybridWeights { text: 0.0, vector: 0.0, graph: 0.0 }, ..ok.clone() },
            HybridQueryError::AllWeightsZero,
        ),
    ];
    for (q, want) in cases {
        assert_eq!(q.validate(), Err(want));
        assert!(matches!(f.db.db.hybrid_query(&q, Some(&f.ann)), Err(HybridError::Query(e)) if e == want));
        assert!(matches!(f.db.db.explain_hybrid(&key(), &q, Some(&f.ann)), Err(HybridError::Query(e)) if e == want));
    }
    assert!(ok.validate().is_ok());
}

#[test]
fn the_limit_caps_the_fused_list() {
    let f = fixture();
    let q = HybridQuery { depth: 1, ..HybridQuery::new("rust database", 2) };
    let o = f.db.db.hybrid_query(&q, Some(&f.ann)).unwrap();
    assert_eq!(o.hits.len(), 2);
    assert_eq!(o.hits[0].unit, f.ids[0]);
}
