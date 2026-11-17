//! Kerno: an embedded database of **units** (typed, versioned records), the **relations**
//! between them, and queries over both. [`Db`] is the one entry point.
//!
//! ```
//! use kerno::{Db, Direction, UnitFilter};
//!
//! # let dir = std::env::temp_dir().join(format!("kerno-doc-{}", std::process::id()));
//! # let _ = std::fs::remove_dir_all(&dir);
//! let db = Db::open(&dir)?;
//!
//! // Store units: a type and an opaque payload each.
//! let note = db.store("note", "Rust has no GC")?;
//! let topic = db.store("topic", "memory")?;
//!
//! // Read one back.
//! let unit = db.get(note)?.expect("just stored");
//! assert_eq!(unit.unit_type, "note");
//! assert_eq!(unit.payload.as_deref(), Some(&b"Rust has no GC"[..]));
//!
//! // Relate two units, then follow the relation.
//! db.relate(note, topic, "about")?;
//! let edges = db.related(note, Direction::Out, Some("about"))?;
//! assert_eq!(edges[0].to, topic);
//!
//! // Query by type.
//! let notes = db.query(&UnitFilter { unit_type: Some("note".into()), ..UnitFilter::default() })?;
//! assert_eq!(notes.len(), 1);
//!
//! db.close()?;
//! # std::fs::remove_dir_all(&dir).expect("remove the doc database");
//! # Ok::<(), kerno::Error>(())
//! ```
//!
//! # What is here
//!
//! The methods of [`Db`] cover the common path. Everything the layers below offer stays
//! reachable: [`units`] is the whole of `kerno-units` (history, as-of reads, change sets with
//! several operations, associative queries, export and import, verification), [`storage`] is the
//! whole of `kerno-storage` (the engine and its [`Config`]), and [`Db::unit_db`] is the
//! [`UnitDb`] a [`Db`] wraps.
//!
//! # Durability
//!
//! [`Db::open`] asks for [`Durability::Sync`]: a commit is on stable storage when it returns.
//! That guarantee is verified on Linux (ext4, xfs) only. Elsewhere the engine refuses `Sync`
//! unless told it may, and [`Db::open`] tells it so; use [`Db::open_with`] and a [`Config`] to
//! choose otherwise.

use std::path::Path;

use kerno_core::vfs::StdVfs;
use kerno_storage::KernoDb;
use kerno_units::{ChangeMeta, NewUnit, RelationProvenance, UnitConfig, UnitDb};

pub use kerno_core::Durability;
pub use kerno_storage as storage;
pub use kerno_storage::{AccessMode, Config};
pub use kerno_units as units;
pub use kerno_units::{Direction, Lifecycle, Relation, RelationId, Unit, UnitError as Error, UnitFilter, UnitId};

/// The result of every [`Db`] method.
pub type Result<T> = std::result::Result<T, Error>;

/// Schema version [`Db::store`] gives a unit; the layer keeps it with the unit and does not
/// interpret it.
const SCHEMA_VERSION: u32 = 1;

/// An open Kerno database: units, the relations between them, and queries over both.
///
/// One process holds a database directory at a time; opening it again while a `Db` is alive
/// fails. Every method takes `&self`, and a `Db` can be shared between threads.
pub struct Db {
    units: UnitDb<KernoDb>,
}

impl Db {
    /// Opens the database in `path`, creating it when `path` holds none.
    ///
    /// Commits are durable ([`Durability::Sync`]); see the [crate documentation](crate#durability)
    /// for the platforms where that is verified.
    ///
    /// # Errors
    ///
    /// The directory cannot be created or read, another handle holds it, or it holds a damaged
    /// or newer-format database.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path, Config { allow_unverified_platform: true, ..Config::default() })
    }

    /// Opens the database in `path` with an explicit engine [`Config`]: read-only access,
    /// no creation of a missing database, buffered durability, cache sizes.
    ///
    /// # Errors
    ///
    /// As [`Db::open`], and `InvalidArgument` for a `Config` the engine refuses (for example
    /// `Durability::Sync` off Linux without `allow_unverified_platform`).
    pub fn open_with(path: impl AsRef<Path>, config: Config) -> Result<Self> {
        let mut layer = UnitConfig::default();
        // The layer reports `CommitInfo::durable` from this, so it must match the engine's.
        layer.engine.durability = config.durability;
        let engine = KernoDb::open(StdVfs::shared(), path.as_ref(), &config)?;
        Ok(Db { units: UnitDb::from_engine(engine, &layer)? })
    }

    /// Stores a new unit of type `unit_type` (1 to 64 bytes of UTF-8) with `payload` as its
    /// content, in one committed change set, and returns its id.
    ///
    /// # Errors
    ///
    /// `unit_type` is empty or too long, the payload is larger than the limit, or the engine
    /// fails.
    pub fn store(&self, unit_type: &str, payload: impl Into<Vec<u8>>) -> Result<UnitId> {
        let new = NewUnit {
            unit_type: unit_type.to_owned(),
            schema_version: SCHEMA_VERSION,
            metadata: Vec::new(),
            payload: payload.into(),
        };
        Ok(self.units.create_unit(new, ChangeMeta::default())?.0)
    }

    /// The unit `id` as of its latest revision, or `None` when no such unit exists.
    ///
    /// # Errors
    ///
    /// The engine fails or finds the unit corrupt.
    pub fn get(&self, id: UnitId) -> Result<Option<Unit>> {
        self.units.get_unit(id)
    }

    /// Relates `from` to `to` with a declared relation of type `relation_type` (1 to 256 bytes,
    /// no NUL), in one committed change set. Parallel relations of one type are allowed.
    ///
    /// # Errors
    ///
    /// Either unit does not exist or is not active, the type is invalid, or the engine fails.
    pub fn relate(&self, from: UnitId, to: UnitId, relation_type: &str) -> Result<RelationId> {
        let mut changes = self.units.begin_changeset(ChangeMeta::default())?;
        let edge = changes.create_relation(from, to, relation_type, RelationProvenance::Declared)?;
        changes.commit()?;
        Ok(edge)
    }

    /// The relations that start at (`Direction::Out`) or end at (`Direction::In`) `unit`,
    /// optionally of one `relation_type`, in relation type then relation id order.
    ///
    /// # Errors
    ///
    /// The engine fails or the relation index disagrees with the relations it indexes.
    pub fn related(&self, unit: UnitId, direction: Direction, relation_type: Option<&str>) -> Result<Vec<Relation>> {
        self.units.snapshot()?.relations_of(unit, direction, relation_type)
    }

    /// Every active unit that matches `filter`, in unit id order.
    ///
    /// # Errors
    ///
    /// The engine fails.
    pub fn query(&self, filter: &UnitFilter) -> Result<Vec<Unit>> {
        Ok(self.units.snapshot()?.query(filter)?.units)
    }

    /// The units layer this `Db` wraps, for what the methods above do not cover.
    pub fn unit_db(&self) -> &UnitDb<KernoDb> {
        &self.units
    }

    /// Closes the database and releases its directory. Dropping a `Db` closes it too, but
    /// without reporting a failure.
    ///
    /// # Errors
    ///
    /// The engine fails to close cleanly.
    pub fn close(self) -> Result<()> {
        self.units.close()
    }
}
