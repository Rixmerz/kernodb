//! Hybrid retrieval: keywords, meaning and graph relations ranked in one
//! query (ROADMAP Phase B).
//!
//! ```text
//! text ──► BM25 (fulltext) ────────────────┐
//! vector ► HNSW (ann) ──► active units ────┼─► Reciprocal Rank Fusion ─► ranked unit ids
//!            └─ top seeds ─► relations ────┘      (weighted)             + per-signal scores
//!                            (assoc_query, `depth` hops)
//! ```
//!
//! # The three signals
//!
//! * **Text**: [`UnitSnapshot::search_text`] on the query text.
//! * **Vector**: the [`AnnIndex`] the caller passes, searched with
//!   [`HybridQuery::vector`], or, through [`UnitDb::hybrid_query`], with the
//!   embedding of the text made by the registered
//!   [`EmbeddingProvider`](crate::EmbeddingProvider). The index is derived data
//!   and may lag the database, so a hit that is not an active unit at the
//!   snapshot is dropped.
//! * **Graph**: the units within [`HybridQuery::depth`] hops of the best
//!   [`SEED_COUNT`] units of the text and vector signals fused, followed over
//!   the relations the query allows ([`HybridQuery::relation_types`],
//!   [`HybridQuery::direction`]) through [`UnitSnapshot::assoc_query`], so the
//!   planner picks the adjacency or the reference path. Nearer units rank
//!   first, ties by unit id. Seeds are not graph candidates: they already
//!   rank through the signals that found them.
//!
//! A signal that cannot run is **skipped, never an error**, and the plan says
//! why ([`SkipReason`]): no index passed, no vector and no provider, weight 0,
//! depth 0, no seed.
//!
//! # Fusion
//!
//! `score(unit) = Σ weight(signal) / (RRF_K + rank(signal, unit))` over the
//! signals that returned the unit, with `rank` starting at 1 and [`RRF_K`] =
//! 60. Only ranks matter, so BM25 scores, distances and hop counts need no
//! common scale. Each signal contributes its best `limit` candidates; hits come
//! in descending score, ties by unit id, at most `limit`. Every hit carries the
//! [`SignalScore`] of each signal that returned it: its rank, the signal's own
//! number (BM25 score, ANN distance, hops) and the share it added.
//!
//! # Explain
//!
//! [`UnitSnapshot::explain_hybrid`] answers with a [`HybridPlan`]: the state,
//! weight and candidate count of each signal, `RRF_K`, and the [`Plan`] of the
//! graph expansion (its candidate paths, costs and choice).
//!
//! `ponytail:` the text and vector candidates are the top `limit` of each
//! signal, with no per-signal pool size; BM25 has no top-k pruning (see
//! [`crate::fulltext`]). `RRF_K` and the seed count are constants, not options.
//! The activity check of a vector hit reads the whole unit; add a head-only
//! read if that shows up.
//!
//! [`Plan`]: crate::plan::Plan

#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use kerno_core::contract::{Engine, TxnEngine};

use crate::ann::AnnIndex;
use crate::assoc::{AssocDirection, AssocError, AssocQuery, MAX_ASSOC_DEPTH, MAX_ASSOC_LIMIT};
use crate::db::{UnitDb, UnitSnapshot};
use crate::embed::EmbedError;
use crate::error::UnitError;
use crate::fingerprint::FingerprintKey;
use crate::fulltext::tokens;
use crate::plan::{HybridPlan, PlanPath, Signal, SignalPlan, SignalState, SkipReason};
use crate::planner::{AssocOutcome, Fallback};
use crate::types::UnitId;

/// The rank offset of Reciprocal Rank Fusion: larger flattens the gap between
/// the first and the tenth candidate. 60 is the value of the original paper.
pub const RRF_K: f64 = 60.0;

/// Units of the fused text and vector signals the graph expands from.
pub const SEED_COUNT: usize = 5;

/// Relation entries the graph expansion may examine.
const GRAPH_VISIT_BUDGET: u64 = 10_000;

/// How much each signal counts in the fusion. Each weight is finite and not
/// negative; 0 turns the signal off; not all three may be 0. Only the ratios
/// matter.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HybridWeights {
    pub text: f64,
    pub vector: f64,
    pub graph: f64,
}

impl Default for HybridWeights {
    fn default() -> Self {
        HybridWeights { text: 1.0, vector: 1.0, graph: 1.0 }
    }
}

impl HybridWeights {
    fn of(&self, signal: Signal) -> f64 {
        match signal {
            Signal::Text => self.text,
            Signal::Vector => self.vector,
            Signal::Graph => self.graph,
        }
    }
}

/// A hybrid query. Build it with [`HybridQuery::new`] and set the fields it
/// leaves at their defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct HybridQuery {
    /// What the keyword signal searches, and what a provider embeds when
    /// `vector` is `None`. May be empty only if `vector` is given.
    pub text: String,
    /// The query vector of the vector signal. `None`: [`UnitDb::hybrid_query`]
    /// embeds `text` with the registered provider; without one the signal is
    /// skipped.
    pub vector: Option<Vec<f32>>,
    /// The relation types the graph signal follows (`None`: any). Present, it
    /// is not empty.
    pub relation_types: Option<BTreeSet<String>>,
    pub direction: AssocDirection,
    /// Hops of the graph signal, `0..=`[`MAX_ASSOC_DEPTH`]; 0 turns it off.
    pub depth: u32,
    /// Most hits, `1..=`[`MAX_ASSOC_LIMIT`].
    pub limit: usize,
    pub weights: HybridWeights,
}

impl HybridQuery {
    /// Keywords only: no vector, any relation in both directions, no
    /// expansion, equal weights.
    pub fn new(text: impl Into<String>, limit: usize) -> Self {
        HybridQuery {
            text: text.into(),
            vector: None,
            relation_types: None,
            direction: AssocDirection::Both,
            depth: 0,
            limit,
            weights: HybridWeights::default(),
        }
    }

    /// Checks the query without reading anything. A query that fails is never run.
    pub fn validate(&self) -> Result<(), HybridQueryError> {
        if self.text.trim().is_empty() && self.vector.is_none() {
            return Err(HybridQueryError::NothingToSearch);
        }
        if self.vector.as_ref().is_some_and(|v| v.is_empty() || v.iter().any(|x| !x.is_finite())) {
            return Err(HybridQueryError::BadVector);
        }
        if self.limit == 0 || self.limit > MAX_ASSOC_LIMIT {
            return Err(HybridQueryError::LimitOutOfRange { limit: self.limit });
        }
        if self.depth > MAX_ASSOC_DEPTH {
            return Err(HybridQueryError::DepthOutOfRange { depth: self.depth });
        }
        if self.relation_types.as_ref().is_some_and(BTreeSet::is_empty) {
            return Err(HybridQueryError::EmptyRelationTypes);
        }
        for signal in Signal::ALL {
            let w = self.weights.of(signal);
            if !w.is_finite() || w < 0.0 {
                return Err(HybridQueryError::BadWeight { signal });
            }
        }
        if Signal::ALL.iter().all(|s| self.weights.of(*s) == 0.0) {
            return Err(HybridQueryError::AllWeightsZero);
        }
        Ok(())
    }
}

/// Why a query was rejected before running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HybridQueryError {
    /// No text and no vector.
    NothingToSearch,
    /// The vector is empty or has a non-finite element.
    BadVector,
    LimitOutOfRange {
        limit: usize,
    },
    DepthOutOfRange {
        depth: u32,
    },
    /// A relation type set that is present and empty would follow nothing.
    EmptyRelationTypes,
    /// A weight is negative, NaN or infinite.
    BadWeight {
        signal: Signal,
    },
    AllWeightsZero,
}

impl fmt::Display for HybridQueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HybridQueryError::NothingToSearch => f.write_str("a hybrid query needs text or a vector"),
            HybridQueryError::BadVector => f.write_str("the query vector is empty or has a non-finite element"),
            HybridQueryError::LimitOutOfRange { limit } => {
                write!(f, "limit {limit} is outside 1..={MAX_ASSOC_LIMIT}")
            }
            HybridQueryError::DepthOutOfRange { depth } => write!(f, "depth {depth} is outside 0..={MAX_ASSOC_DEPTH}"),
            HybridQueryError::EmptyRelationTypes => f.write_str("the relation type set is empty"),
            HybridQueryError::BadWeight { signal } => {
                write!(f, "the {signal:?} weight is negative or not finite")
            }
            HybridQueryError::AllWeightsZero => f.write_str("every weight is 0"),
        }
    }
}

impl std::error::Error for HybridQueryError {}

/// Errors of a hybrid query.
#[derive(Debug)]
pub enum HybridError {
    /// The query was rejected before running.
    Query(HybridQueryError),
    /// The provider could not embed the text.
    Embed(EmbedError),
    /// The graph signal failed.
    Assoc(AssocError),
    /// A read, or the vector index (for instance a query vector of another
    /// dimension than the index), failed.
    Unit(UnitError),
}

impl fmt::Display for HybridError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HybridError::Query(e) => write!(f, "invalid hybrid query: {e}"),
            HybridError::Embed(e) => write!(f, "hybrid query could not embed its text: {e}"),
            HybridError::Assoc(e) => write!(f, "hybrid query graph signal failed: {e}"),
            HybridError::Unit(e) => write!(f, "hybrid query read failed: {e}"),
        }
    }
}

impl std::error::Error for HybridError {}

impl From<HybridQueryError> for HybridError {
    fn from(e: HybridQueryError) -> Self {
        HybridError::Query(e)
    }
}

impl From<EmbedError> for HybridError {
    fn from(e: EmbedError) -> Self {
        HybridError::Embed(e)
    }
}

impl From<AssocError> for HybridError {
    fn from(e: AssocError) -> Self {
        HybridError::Assoc(e)
    }
}

impl From<UnitError> for HybridError {
    fn from(e: UnitError) -> Self {
        HybridError::Unit(e)
    }
}

/// What one signal said about a unit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SignalScore {
    /// Position in the signal's own ranking, from 1.
    pub rank: usize,
    /// The signal's own number: the BM25 score (higher is better), the ANN
    /// distance (lower is better; `1 - cos` or Euclidean, as the index is
    /// configured) or the hops from the nearest seed.
    pub raw: f64,
    /// What this signal added to [`HybridHit::score`]: `weight / (RRF_K + rank)`.
    pub rrf: f64,
}

/// A unit the query ranked, with the part each signal played.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HybridHit {
    pub unit: UnitId,
    /// The fused score: the sum of the `rrf` of the signals below.
    pub score: f64,
    pub text: Option<SignalScore>,
    pub vector: Option<SignalScore>,
    pub graph: Option<SignalScore>,
}

impl HybridHit {
    fn slot(&mut self, signal: Signal) -> &mut Option<SignalScore> {
        match signal {
            Signal::Text => &mut self.text,
            Signal::Vector => &mut self.vector,
            Signal::Graph => &mut self.graph,
        }
    }
}

/// The answer of a hybrid query.
#[derive(Clone, Debug, PartialEq)]
pub struct HybridOutcome {
    /// Best first.
    pub hits: Vec<HybridHit>,
    /// What each signal did, in the order text, vector, graph.
    pub signals: Vec<SignalPlan>,
    /// The path that answered the graph signal; `None` if it did not run.
    pub graph_path: Option<PlanPath>,
    /// Set when the graph's adjacency path was abandoned for the reference one.
    pub fallback: Option<Fallback>,
}

/// A signal's candidates in rank order, with each one's own number.
type Ranked = Vec<(UnitId, f64)>;

/// What the three signals returned, before fusion.
pub(crate) struct Signals {
    /// Indexed like [`Signal::ALL`].
    ranked: [Ranked; 3],
    pub(crate) plans: Vec<SignalPlan>,
    /// The graph expansion that ran, and its answer.
    pub(crate) graph: Option<(AssocQuery, AssocOutcome)>,
}

fn plan_of(signal: Signal, weight: f64, state: SignalState, candidates: usize) -> SignalPlan {
    SignalPlan { signal, weight, state, candidates }
}

/// `Σ weight / (RRF_K + rank)` over the lists, best `limit` first.
fn fuse(lists: &[(Signal, f64, &Ranked)], limit: usize) -> Vec<HybridHit> {
    let mut by_unit: BTreeMap<UnitId, HybridHit> = BTreeMap::new();
    for &(signal, weight, list) in lists {
        for (i, &(unit, raw)) in list.iter().enumerate() {
            let rank = i + 1;
            let rrf = weight / (RRF_K + rank as f64);
            let hit =
                by_unit.entry(unit).or_insert(HybridHit { unit, score: 0.0, text: None, vector: None, graph: None });
            hit.score += rrf;
            *hit.slot(signal) = Some(SignalScore { rank, raw, rrf });
        }
    }
    let mut hits: Vec<HybridHit> = by_unit.into_values().collect();
    hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.unit.cmp(&b.unit)));
    hits.truncate(limit);
    hits
}

impl<E: Engine> UnitSnapshot<E> {
    /// Runs the three signals of `q` (see the [module documentation](self)).
    pub(crate) fn hybrid_signals<A: Engine>(
        &self,
        q: &HybridQuery,
        ann: Option<&AnnIndex<A>>,
    ) -> Result<Signals, HybridError> {
        q.validate()?;
        let w = &q.weights;
        let skip = |signal, why| plan_of(signal, w.of(signal), SignalState::Skipped(why), 0);

        let mut text = Ranked::new();
        let text_plan = if w.text == 0.0 {
            skip(Signal::Text, SkipReason::ZeroWeight)
        } else if tokens(&q.text).next().is_none() {
            skip(Signal::Text, SkipReason::NoQueryText)
        } else {
            text = self.search_text(&q.text, q.limit)?.into_iter().map(|h| (h.unit, h.score)).collect();
            plan_of(Signal::Text, w.text, SignalState::Used, text.len())
        };

        let mut vector = Ranked::new();
        let vector_plan = match (ann, q.vector.as_deref()) {
            _ if w.vector == 0.0 => skip(Signal::Vector, SkipReason::ZeroWeight),
            (None, _) => skip(Signal::Vector, SkipReason::NoVectorIndex),
            (Some(_), None) => skip(Signal::Vector, SkipReason::NoQueryVector),
            (Some(index), Some(v)) => {
                for hit in index.search(v, q.limit)? {
                    // The index may lag the database: only active units are answers.
                    if self.reference_get(hit.unit)?.is_some() {
                        vector.push((hit.unit, f64::from(hit.distance)));
                    }
                }
                plan_of(Signal::Vector, w.vector, SignalState::Used, vector.len())
            }
        };

        let seeds: Vec<UnitId> =
            fuse(&[(Signal::Text, w.text, &text), (Signal::Vector, w.vector, &vector)], SEED_COUNT)
                .into_iter()
                .map(|h| h.unit)
                .collect();
        let mut graph = Ranked::new();
        let mut ran = None;
        let graph_plan = if w.graph == 0.0 {
            skip(Signal::Graph, SkipReason::ZeroWeight)
        } else if q.depth == 0 {
            skip(Signal::Graph, SkipReason::NoExpansion)
        } else if seeds.is_empty() {
            skip(Signal::Graph, SkipReason::NoSeeds)
        } else {
            let mut aq = AssocQuery::new(seeds, q.depth, q.limit, GRAPH_VISIT_BUDGET);
            aq.relation_types.clone_from(&q.relation_types);
            aq.direction = q.direction;
            let outcome = self.assoc_query(&aq)?;
            graph = outcome.result.hits.iter().map(|h| (h.unit, f64::from(h.distance))).collect();
            ran = Some((aq, outcome));
            plan_of(Signal::Graph, w.graph, SignalState::Used, graph.len())
        };

        Ok(Signals { ranked: [text, vector, graph], plans: vec![text_plan, vector_plan, graph_plan], graph: ran })
    }

    /// Answers `q`: the text, vector and graph signals fused by weighted
    /// Reciprocal Rank Fusion, with the score each signal gave every hit.
    /// `ann` is the vector index the vector signal searches; without it, or
    /// without `q.vector`, that signal is skipped. This call never embeds
    /// text: [`UnitDb::hybrid_query`] does when a provider is registered.
    ///
    /// # Errors
    ///
    /// [`HybridError::Query`] for a query [`HybridQuery::validate`] rejects;
    /// [`HybridError::Unit`] for a failed read or a vector the index refuses.
    pub fn hybrid_query<A: Engine>(
        &self,
        q: &HybridQuery,
        ann: Option<&AnnIndex<A>>,
    ) -> Result<HybridOutcome, HybridError> {
        let s = self.hybrid_signals(q, ann)?;
        let lists: Vec<(Signal, f64, &Ranked)> =
            Signal::ALL.iter().zip(&s.ranked).map(|(signal, list)| (*signal, q.weights.of(*signal), list)).collect();
        Ok(HybridOutcome {
            hits: fuse(&lists, q.limit),
            signals: s.plans,
            graph_path: s.graph.as_ref().map(|(_, o)| o.path),
            fallback: s.graph.and_then(|(_, o)| o.fallback),
        })
    }
}

impl<E: TxnEngine> UnitDb<E> {
    /// [`UnitSnapshot::hybrid_query`] on a snapshot of the latest commit. When
    /// `q.vector` is `None`, a vector index is given and an embedding provider
    /// is registered ([`UnitDb::set_embedding_provider`]), the text is embedded
    /// first, outside any transaction.
    pub fn hybrid_query<A: Engine>(
        &self,
        q: &HybridQuery,
        ann: Option<&AnnIndex<A>>,
    ) -> Result<HybridOutcome, HybridError> {
        let q = self.with_query_vector(q, ann)?;
        self.snapshot()?.hybrid_query(&q, ann)
    }

    /// [`UnitSnapshot::explain_hybrid`] on a snapshot of the latest commit,
    /// with the text embedded as [`UnitDb::hybrid_query`] does.
    pub fn explain_hybrid<A: Engine>(
        &self,
        key: &FingerprintKey,
        q: &HybridQuery,
        ann: Option<&AnnIndex<A>>,
    ) -> Result<HybridPlan, HybridError> {
        let q = self.with_query_vector(q, ann)?;
        self.snapshot()?.explain_hybrid(key, &q, ann)
    }

    /// `q` with its vector filled in by the registered provider when it is
    /// missing and the vector signal could use it.
    pub(crate) fn with_query_vector<'q, A: Engine>(
        &self,
        q: &'q HybridQuery,
        ann: Option<&AnnIndex<A>>,
    ) -> Result<Cow<'q, HybridQuery>, HybridError> {
        q.validate()?;
        let wanted = q.vector.is_none() && ann.is_some() && q.weights.vector > 0.0 && !q.text.trim().is_empty();
        let Some(provider) = self.embedding_provider().filter(|_| wanted) else {
            return Ok(Cow::Borrowed(q));
        };
        let mut vectors = provider.embed(&[q.text.as_str()])?;
        if vectors.len() != 1 {
            return Err(EmbedError::BadOutput(format!("{} vectors for 1 text", vectors.len())).into());
        }
        Ok(Cow::Owned(HybridQuery { vector: vectors.pop(), ..q.clone() }))
    }
}
