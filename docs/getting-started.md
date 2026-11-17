# Primeros pasos con Kerno

Kerno es una base de datos embebida de **unidades** (registros con un tipo y un contenido), las **relaciones** entre ellas y consultas sobre ambas. Esta guía cubre cómo instalar la crate `kerno`, abrir una base, guardar y recuperar memoria en cinco minutos, y dónde están los tres ejemplos completos.

Estado: no hay versión 1.0 ni promesa de estabilidad de la API (ver [README](../README.md#status)). La entrada «publicada en crates.io» de la [hoja de ruta](../ROADMAP.md) sigue sin marcar, así que hoy la dependencia se añade por ruta.

## Requisitos

- Rust 1.89 o posterior (el `rust-version` del workspace). Esta guía se comprobó con Rust 1.95.
- macOS o Linux. Esta guía y los ejemplos se ejecutaron en macOS. En Linux el código es el mismo, pero aquí no se ha ejecutado.

## Instalar

Desde un checkout del repositorio, añade la dependencia a tu `Cargo.toml`:

```toml
[dependencies]
kerno = { path = "ruta/a/kernodb/crates/kerno" }
```

## Abrir una base

```rust
let db = Db::open("mi-base")?;
```

`Db::open` crea el directorio si no existe y lo abre si existe. Una base pertenece a un solo proceso a la vez: un segundo `Db::open` sobre el mismo directorio falla mientras el primero esté vivo. `db.close()` cierra la base; si el `Db` se descarta sin cerrarlo, también se cierra, pero sin informar de errores.

### Durabilidad y macOS

`Db::open` pide `Durability::Sync`: cuando un commit retorna, ya está en almacenamiento estable. Esa garantía está **verificada solo en Linux** (ext4, xfs). En macOS el motor rechaza `Sync` salvo que se le permita, y `Db::open` se lo permite. Por eso `Db::open` funciona en macOS, pero allí la durabilidad no está verificada.

El caso que falla es construir la configuración a mano con `Db::open_with` y el `Config` por defecto, que pide `Sync` sin permiso:

```text
Error: Storage(InvalidArgument("durability not verified on this platform"))
```

En macOS hay dos salidas:

- `Config { durability: Durability::Buffered, ..Config::default() }`: los commits no esperan al disco. Un fallo de energía puede perder los últimos.
- `Config { allow_unverified_platform: true, ..Config::default() }`: mantiene `Sync`, sin la verificación de Linux.

## Cinco minutos: guardar y recuperar

```rust
use kerno::{Db, Direction, UnitFilter};

fn main() -> Result<(), kerno::Error> {
    let db = Db::open("mi-base")?;

    let note = db.store("note", "Rust no tiene GC")?;
    let topic = db.store("topic", "memoria")?;
    db.relate(note, topic, "about")?;

    let unit = db.get(note)?.expect("recién guardada");
    println!("payload: {}", String::from_utf8_lossy(unit.payload.as_deref().unwrap_or_default()));

    let notes = db.query(&UnitFilter { unit_type: Some("note".into()), ..UnitFilter::default() })?;
    println!("notas: {}", notes.len());

    let edges = db.related(note, Direction::Out, Some("about"))?;
    println!("relacionada con el tema: {}", edges[0].to == topic);

    db.close()?;
    Ok(())
}
```

Salida real (primera ejecución, con la base vacía):

```text
payload: Rust no tiene GC
notas: 1
relacionada con el tema: true
```

Lo que devuelve cada llamada:

- `store(tipo, contenido)` guarda una unidad y devuelve su `UnitId`. El tipo tiene de 1 a 64 bytes UTF-8; el contenido son bytes.
- `get(id)` devuelve `Option<Unit>`: `None` si no existe.
- `relate(desde, hasta, tipo)` crea una relación y devuelve su `RelationId`. El tipo tiene de 1 a 256 bytes, sin NUL. Dos relaciones del mismo tipo entre los mismos extremos son permitidas.
- `related(unidad, Direction::Out | Direction::In, Some(tipo))` lista las relaciones que salen de la unidad (`Out`) o llegan a ella (`In`).
- `query(&UnitFilter)` lista las unidades activas que cumplen el filtro. `UnitFilter` filtra por `unit_type` y `schema_version`; no hay búsqueda por contenido.

Los identificadores de unidades y relaciones son UUIDv7, que empiezan por la marca de tiempo. Dentro de un proceso, `query` y `related` devuelven en orden de creación; los ejemplos de historial de chat y de documentos dependen de ese orden y lo comprueban.

Lo que la fachada no cubre está en `kerno::units` (la capa `kerno-units` completa) y en `Db::unit_db()`, que da acceso a la `UnitDb` que envuelve `Db`. Según la [documentación de la crate](../crates/kerno/src/lib.rs), eso incluye historial, lecturas en un instante pasado, conjuntos de cambios con varias operaciones, consultas asociativas, exportación e importación, y verificación.

## Tres ejemplos completos

Cada ejemplo usa solo la API pública de `kerno`, guarda su base en el directorio temporal del sistema, comprueba sus resultados con `assert!` y borra su base al terminar. Se ejecutan desde la raíz del repositorio:

| Ejemplo | Qué muestra |
|---|---|
| [`agent_memory`](../crates/kerno/examples/agent_memory.rs) | Hechos que aprende un agente, relacionados con sus temas; recuperación por tema tras cerrar y reabrir la base |
| [`chat_history`](../crates/kerno/examples/chat_history.rs) | Mensajes como unidades, una conversación como unidad, respuestas enlazadas a su pregunta; la conversación se reproduce en orden |
| [`document_store`](../crates/kerno/examples/document_store.rs) | Documentos con sus párrafos como unidades relacionadas; búsqueda en los párrafos y reconstrucción del documento |

```text
cargo run -p kerno --example agent_memory
```

Salida real de `agent_memory`:

```text
about deploy:
  - The staging deploy runs on Fridays at 17:00.
  - Rollback is done with the previous image tag.
about auth:
  - Tokens expire after 15 minutes.
memories stored: 3
```

Salida real de `chat_history` (`cargo run -p kerno --example chat_history`):

```text
user_message        Does Kerno need a server?
assistant_message   No: it is an embedded library.
user_message        Can two processes open it?
assistant_message   One process holds a directory at a time.
answers linked to their question: 2
```

Salida real de `document_store` (`cargo run -p kerno --example document_store`):

```text
[Backup runbook] Backups run every night at 02:00 and are kept for thirty days.
[Backup runbook] To restore, stop the service and copy the latest backup back into place.
rebuilt runbook matches the original: true
documents: 2
```
