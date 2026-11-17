# kerno

Kerno is an embedded database of **units** (typed, versioned records), the **relations**
between them, and queries over both. This crate is the one entry point: `kerno::Db`.

```rust
use kerno::{Db, Direction, UnitFilter};

let db = Db::open("my-db")?;

let note = db.store("note", "Rust has no GC")?;
let topic = db.store("topic", "memory")?;
db.relate(note, topic, "about")?;

let unit = db.get(note)?.expect("just stored");
assert_eq!(unit.payload.as_deref(), Some(&b"Rust has no GC"[..]));

let notes = db.query(&UnitFilter { unit_type: Some("note".into()), ..UnitFilter::default() })?;
assert_eq!(notes.len(), 1);
let edges = db.related(note, Direction::Out, Some("about"))?;
assert_eq!(edges[0].to, topic);
```

The runnable version of this example is in the crate documentation (`cargo doc -p kerno --open`).
Everything the layers below offer is still reachable: `kerno::units` is `kerno-units`,
`kerno::storage` is `kerno-storage`, and `Db::unit_db` hands out the underlying `UnitDb`.

To administer a database directory from a shell, use the `kerno` command-line tool of the
`kerno-cli` crate.

## Durability

`Db::open` asks for `Durability::Sync` (every commit is on stable storage when it returns). The
guarantee is verified on Linux (ext4, xfs) only; elsewhere the engine refuses `Sync` unless told
it may, and `Db::open` tells it so. Use `Db::open_with` and a `Config` to choose otherwise.

## License

MIT OR Apache-2.0.
