//! The facade through its public API only, on real directories.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use kerno::{AccessMode, Config, Db, Direction, Lifecycle, UnitFilter};

/// A fresh directory, removed when the test ends, pass or fail.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "kerno-facade-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("create the test directory");
        TempDir(dir)
    }

    fn db(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn of_type(unit_type: &str) -> UnitFilter {
    UnitFilter { unit_type: Some(unit_type.to_owned()), ..UnitFilter::default() }
}

#[test]
fn store_then_get_returns_the_unit() {
    let dir = TempDir::new();
    let db = Db::open(dir.db()).unwrap();
    let id = db.store("note", "hello").unwrap();
    let unit = db.get(id).unwrap().expect("the unit exists");
    assert_eq!(unit.id, id);
    assert_eq!(unit.unit_type, "note");
    assert_eq!(unit.lifecycle, Lifecycle::Active);
    assert_eq!(unit.payload.as_deref(), Some(&b"hello"[..]));
}

#[test]
fn get_of_an_unknown_id_is_none() {
    let dir = TempDir::new();
    let db = Db::open(dir.db()).unwrap();
    let other = TempDir::new();
    let foreign = {
        let db2 = Db::open(other.db()).unwrap();
        let id = db2.store("note", "elsewhere").unwrap();
        db2.close().unwrap();
        id
    };
    assert!(db.get(foreign).unwrap().is_none());
}

#[test]
fn units_survive_close_and_reopen() {
    let dir = TempDir::new();
    let db = Db::open(dir.db()).unwrap();
    let a = db.store("note", b"bytes".to_vec()).unwrap();
    let b = db.store("topic", "t").unwrap();
    db.relate(a, b, "about").unwrap();
    db.close().unwrap();

    let db = Db::open(dir.db()).unwrap();
    assert_eq!(db.get(a).unwrap().unwrap().payload.as_deref(), Some(&b"bytes"[..]));
    assert_eq!(db.related(a, Direction::Out, None).unwrap().len(), 1);
}

#[test]
fn relate_is_visible_from_both_ends_and_filters_by_type() {
    let dir = TempDir::new();
    let db = Db::open(dir.db()).unwrap();
    let note = db.store("note", "n").unwrap();
    let topic = db.store("topic", "t").unwrap();
    let edge = db.relate(note, topic, "about").unwrap();
    db.relate(note, topic, "cites").unwrap();

    let out = db.related(note, Direction::Out, Some("about")).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!((out[0].id, out[0].from, out[0].to), (edge, note, topic));

    let incoming = db.related(topic, Direction::In, None).unwrap();
    assert_eq!(incoming.len(), 2);
    assert!(db.related(topic, Direction::Out, None).unwrap().is_empty());
}

#[test]
fn query_filters_by_type_and_lists_every_active_unit_without_a_filter() {
    let dir = TempDir::new();
    let db = Db::open(dir.db()).unwrap();
    let n1 = db.store("note", "1").unwrap();
    let n2 = db.store("note", "2").unwrap();
    db.store("topic", "t").unwrap();

    let mut notes: Vec<_> = db.query(&of_type("note")).unwrap().into_iter().map(|u| u.id).collect();
    notes.sort();
    let mut expected = vec![n1, n2];
    expected.sort();
    assert_eq!(notes, expected);
    assert_eq!(db.query(&UnitFilter::default()).unwrap().len(), 3);
    assert!(db.query(&of_type("absent")).unwrap().is_empty());
}

#[test]
fn invalid_input_is_an_error_and_writes_nothing() {
    let dir = TempDir::new();
    let db = Db::open(dir.db()).unwrap();
    assert!(db.store("", "x").is_err());
    assert!(db.store(&"t".repeat(65), "x").is_err());
    let a = db.store("note", "a").unwrap();
    assert!(db.relate(a, a, "").is_err());
    assert!(db.related(a, Direction::Out, None).unwrap().is_empty());
    assert_eq!(db.query(&UnitFilter::default()).unwrap().len(), 1);
}

#[test]
fn relating_a_unit_that_does_not_exist_fails() {
    let dir = TempDir::new();
    let other = TempDir::new();
    let db = Db::open(dir.db()).unwrap();
    let a = db.store("note", "a").unwrap();
    let foreign = Db::open(other.db()).unwrap().store("note", "b").unwrap();
    assert!(db.relate(a, foreign, "about").is_err());
    assert!(db.related(a, Direction::Out, None).unwrap().is_empty());
}

#[test]
fn a_second_open_of_a_held_directory_fails() {
    let dir = TempDir::new();
    let _held = Db::open(dir.db()).unwrap();
    assert!(Db::open(dir.db()).is_err());
}

#[test]
fn open_with_read_only_reads_and_refuses_a_missing_database() {
    let dir = TempDir::new();
    let db = Db::open(dir.db()).unwrap();
    let id = db.store("note", "kept").unwrap();
    db.close().unwrap();

    let read_only = Config {
        access: AccessMode::ReadOnly,
        create_if_missing: false,
        allow_unverified_platform: true,
        ..Config::default()
    };
    let db = Db::open_with(dir.db(), read_only.clone()).unwrap();
    assert_eq!(db.get(id).unwrap().unwrap().payload.as_deref(), Some(&b"kept"[..]));
    assert!(db.store("note", "no").is_err());
    db.close().unwrap();

    let empty = TempDir::new();
    assert!(Db::open_with(empty.db().join("none"), read_only).is_err());
}

#[test]
fn the_layers_stay_reachable_through_the_facade() {
    let dir = TempDir::new();
    let db = Db::open(dir.db()).unwrap();
    let id = db.store("note", "v1").unwrap();
    let snapshot = db.unit_db().snapshot().unwrap();
    assert_eq!(snapshot.get_unit(id).unwrap().unwrap().head, kerno::units::RevNo(1));
}
