# Capa de unidades v5: conteos de unidades vivas por tipo

| Campo | Valor |
|---|---|
| Estado | Normativo desde el paquete P5 posterior a la Etapa 9 (cierra el defecto K2 de [etapa9-k-e3-7.md](../architecture/etapa9-k-e3-7.md)). Cambio de formato aprobado por el propietario el 2026-11-14 (opción A de [post9-pendientes.md](../architecture/post9-pendientes.md), punto 2) |
| Versión de la capa | `layer_version = 5`, `envelope_version = 1` |
| Relacionado con | [units-v1](units-v1.md), [v2](units-v2.md), [v3](units-v3.md) y [v4](units-v4.md) (no se editan; la reserva de v4 §3 para las etiquetas `0x73`–`0x7F` se levanta aquí solo para `0x73`), [formato v1 del motor](v1.md) (congelado, sin cambios), [fixtures](../architecture/etapa9-fixtures.md) §6 |

Este documento especifica, byte a byte, lo que la capa de unidades añade en la versión 5: un registro de conteo por cada tipo de unidad (`unit_type`) con el número de unidades `Active` de ese tipo. Como en las versiones anteriores es una **clave y un valor ordinarios** del motor: no cambia ningún byte del formato v1 del motor. «Debe» y «no debe» son normativos.

## 1. Para qué

Las entradas `IDX_TYPE` (`0x52`) se leen con un recorrido de rango, y el total de `IDX_META` (`0x50`) solo guarda el índice primario entero. Una entrada perdida no deja huella: una consulta por tipo por la ruta `IDX_TYPE` devolvía una unidad de menos, sin error (defecto K2), y una entrada `IDX_PRIMARY` perdida pasaba inadvertida si además se rebajaba el total de `IDX_META` hasta coincidir con lo que quedaba. Nada decía cuántas unidades tiene un tipo salvo las propias entradas. El conteo es la marca contra la que el lector compara lo que recorrió, como el de [units-v4.md](units-v4.md) para la adyacencia.

**Por qué un registro propio y no un campo de `IDX_META`.** `IDX_META` lo escribe solo una reconstrucción del índice y su marca de agua define la frescura (I-23): si los escritores lo reescribieran en cada commit, el índice nunca podría estar `Ready`. El conteo, en cambio, lo mantiene cada escritor exista o no un índice, de modo que es un testigo independiente de lo que el índice debe contener. Además, un valor con un mapa de tipos crecería sin límite y obligaría a releerlo entero para tocar un tipo; un registro por tipo se lee con una lectura puntual.

## 2. Qué es la versión 5 de la capa

Se sigue el precedente de [units-v4.md](units-v4.md) §2:

- La marca `LAYER_META "layer"` lleva `layer_version = 5` **si y solo si** la base tiene o tuvo un registro `0x73`. Una base sin ninguno conserva la marca que tenía (1, 2, 3 o 4).
- La versión 5 se escribe **en la misma transacción** que el primer registro `0x73` y **nunca se baja**. Quien reescribe la marca conserva su `history_policy`. La versión 5 incluye todo lo de la 4.
- **Consecuencia para las builds anteriores.** Un lector de capa 1 a 4 lee la marca antes que ninguna otra clave y rechaza la base completa: `IncompatibleLayer` con la regla UNIT-16 y `found_layer_version = 5`. No escribe nada. Como casi toda base crea alguna unidad, **toda base con una unidad creada por esta build deja de abrirse con una build sin esta versión**. Un lector de esta versión rechaza `layer_version > 5`.
- Una marca con `layer_version < 5` y claves `0x73` es corrupción (UNIT-48).
- **Una base escrita antes de esta capa no se migra.** Abrir no escribe nada (I-18). El conteo de un tipo aparece cuando una escritura mueve una unidad de ese tipo dentro o fuera de `Active` (§5). Hasta entonces la base se lee exactamente como antes.

## 3. Claves

| Tag | Nombre | Campos tras el tag | Longitud |
|---|---|---|---|
| `0x73` | `TYPE_COUNT` | `type_len[1]` ‖ `unit_type` (`type_len` = 1..=64 B) | 3..=66 |

- `unit_type`: UTF-8 y no vacío, como en `UNIT_HEAD`. **Puede contener NUL**: a diferencia de un tipo de relación, un tipo de unidad no lo prohíbe, y por eso la clave lleva el prefijo de longitud (igual que `IDX_TYPE`, [units-v1.md](units-v1.md) §3.11) y no un terminador.
- Una longitud total distinta de `2 + type_len`, o fuera de 3..=66, es UNIT-3. Un `unit_type` vacío o que no es UTF-8 es UNIT-12.
- Las claves quedan fuera de `Key` de `codec.rs`, igual que las de v3 y v4; `verify_units` las lee aparte. Las etiquetas `0x74`–`0x7F` siguen reservadas (UNIT-2).

## 4. Valores

El valor tiene **10 bytes**: la cabecera común y un `u64` big-endian, la misma forma que [units-v4.md](units-v4.md) §4.

| # | Campo | Tipo | Restricción |
|---|---|---|---|
| 1 | `envelope_version` | `u8` | `1` |
| 2 | `reserved_flags` | `u8` | `0` (otro valor: UNIT-8) |
| 3 | `count` | `u64` | `>= 0`: el número de unidades `Active` de ese tipo |

**El cero se guarda.** A diferencia del conteo de adyacencia, un tipo que llegó a tener unidades conserva su registro con `count = 0`. Así un registro ausente significa siempre «tipo nunca contado» (una base de antes de esta capa) y el escritor no recorre las cabeceras de nuevo para un tipo que ya conoce. El coste son unos pocos bytes por tipo que haya existido.

Sin bytes sobrantes (UNIT-10). Orden de evaluación: la cabecera del valor antes que la clave (UNIT-6, UNIT-7, UNIT-8), después la clave (UNIT-3, UNIT-12), por último la longitud del valor (UNIT-9, UNIT-10).

## 5. Semántica

**Qué cuenta.** El número de unidades con `lifecycle = Active` y ese `unit_type`: exactamente las que tienen entrada en `IDX_PRIMARY` e `IDX_TYPE` cuando el índice está `Ready`. Las archivadas y las borradas no cuentan. El conteo es por tipo, no por `(tipo, schema_version)`: cambiar la versión de esquema de una unidad (`update`, `restore`) no lo toca.

**Escritor.** El conteo cambia en la misma transacción que la cabecera de la unidad, sobre el conteo **tal como lo ve el conjunto de cambios** (varias operaciones en uno se componen):

| Operación | Efecto |
|---|---|
| `create` | +1 al tipo |
| `archive` | −1 |
| `unarchive` | +1 |
| `delete` de una unidad `Active` | −1 |
| `delete` de una unidad `Archived` | ninguno (ya salió del conteo) |
| `update`, `restore` | ninguno (el tipo y `Active` no cambian) |
| retención, `reclaim`, `compact` | ninguno (no tocan el conjunto de unidades activas) |
| importación lógica | +1 por cada unidad cuya cabecera final es `Active`, por el mismo camino de escritura |

Un conjunto de cambios que se descarta, que se cierra por su límite o cuya operación se rechaza no deja conteo: el conteo se planea con lecturas **después** de todas las comprobaciones que pueden rechazar la operación y **antes** de la primera escritura (en P1 una creación rechazada dejó contadores huérfanos; aquí no puede ocurrir). Si el registro no existe, el escritor cuenta primero las cabeceras `Active` de ese tipo (un recorrido de todo el rango `UNIT_HEAD`, una sola vez por tipo y base) y parte de ese número; es el caso de una base de antes de esta capa y el de un tipo que nunca tuvo unidades.

Coste: una lectura puntual y **una escritura más** por cada `create`, `archive`, `unarchive` y `delete` (en el mismo lote del motor, que cuenta esa escritura contra su límite de operaciones); el recorrido de arranque ocurre una vez por tipo.

**Lector.**

- *Ruta `IDX_TYPE`* (filtro con `unit_type`): **una lectura puntual** más, la del registro de ese tipo. Si existe, el recorrido cubre **todo el rango del tipo**, aunque el filtro fije `schema_version` (las entradas de otras versiones se saltan por su clave, sin abrir la unidad), y el número de entradas recorridas debe ser el conteo. Sin registro, el recorrido es el pedido, como antes.
- *Ruta `IDX_PRIMARY`*: **un recorrido de rango** más, sobre todos los registros `0x73` (uno por tipo). La ruta ya visita todas las entradas sea cual sea el filtro; las cuenta por tipo y compara cada tipo con registro. Esto ve el caso K2: la entrada perdida con el total de `IDX_META` rebajado hasta coincidir.

Un tipo con registro cuyo número de entradas recorridas es distinto (más o menos, **cero incluido**) es `Corruption`. `query` responde entonces por la ruta de referencia con `Fallback` `Corrupt`, y la respuesta es completa. Un tipo con entradas y sin registro **no es hallazgo**: es indistinguible de una base de antes de esta capa. La comprobación de `IDX_META` (total de entradas) sigue como estaba.

**Verificador** (`verify_units`):

| Id | Regla | Clase |
|---|---|---|
| UNIT-47 | Un registro `0x73` cuyo conteo no es el número de cabeceras `Active` de su tipo (también un registro mayor que cero de un tipo sin ninguna unidad) | `Corruption` |
| UNIT-48 | Registros `0x73` en una base cuya marca tiene `layer_version < 5` | `Corruption` |

UNIT-47 compara con las **cabeceras**, no con las entradas del índice: el índice puede estar legítimamente `Stale` o sin construir. UNIT-37 y UNIT-38 siguen siendo las reglas de las entradas que faltan; UNIT-47 explica por qué la lectura se niega. Un registro que no decodifica es un hallazgo de estructura y no se compara; con una cabecera que no decodifica la comparación se omite (no se sabe de qué tipo es).

## 6. Vectores

`crates/kerno-units/tests/type_counts.rs` (`vectors_of_the_document_match_the_codec_byte_for_byte`) lee esta tabla, construye las filas `ok` con el escritor de producción y las compara **byte a byte**, y decodifica cada fila negativa y comprueba la regla. La prueba fija los recuentos (4 positivos, 11 negativos, 1 marca positiva y 2 negativas).

| Nombre | Clave (hex) | Valor (hex) | Resultado |
|---|---|---|---|
| `key_doc_3` | `7303646f63` | `01000000000000000003` | ok |
| `key_a_0` | `730161` | `01000000000000000000` | ok |
| `key_nul_7` | `7303610062` | `01000000000000000007` | ok |
| `key_utf8_300` | `7302c3a9` | `0100000000000000012c` | ok |
| `key_unit3_tag_only` | `73` | `01000000000000000001` | UNIT-3 |
| `key_unit3_no_type` | `7300` | `01000000000000000001` | UNIT-3 |
| `key_unit3_length_over` | `7303646f` | `01000000000000000001` | UNIT-3 |
| `key_unit3_length_under` | `7302646f63` | `01000000000000000001` | UNIT-3 |
| `key_unit3_long_type` | `73416161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161` | `01000000000000000001` | UNIT-3 |
| `key_unit12_not_utf8` | `7301ff` | `01000000000000000001` | UNIT-12 |
| `value_unit6_env0` | `7303646f63` | `00000000000000000003` | UNIT-6 |
| `value_unit7_env2` | `7303646f63` | `02000000000000000003` | UNIT-7 |
| `value_unit8_flags` | `7303646f63` | `01010000000000000003` | UNIT-8 |
| `value_unit9_short` | `7303646f63` | `0100000000` | UNIT-9 |
| `value_unit10_trailing` | `7303646f63` | `0100000000000000000300` | UNIT-10 |

Marcas de capa. La columna «Lector» es el `layer_version` máximo que conoce el lector:

| Nombre | Bytes (hex) | Lector | Resultado |
|---|---|---|---|
| `mark_v5` | `01000000000502` | `5` | ok |
| `mark_v5_layer4_reader` | `01000000000502` | `4` | UNIT-16 |
| `mark_v5_layer3_reader` | `01000000000502` | `3` | UNIT-16 |

## 7. Límites (normativo: lo que el conteo no ve)

1. **Tipo de antes de la capa 5.** No tiene conteo hasta que una escritura mueve una unidad de ese tipo dentro o fuera de `Active`. Hasta entonces la lectura se comporta como antes: una entrada `IDX_TYPE` perdida **sigue siendo invisible** desde la ruta `IDX_TYPE`. A diferencia de [units-v4.md](units-v4.md) §7.1, cuando se crea el primer conteo de un tipo antiguo este parte de las **cabeceras** y no de las entradas: una entrada `IDX_TYPE` ya perdida no se descuenta, y desde ese momento la lectura por tipo la ve (el conteo dice una unidad más que las entradas). No se escribe nada al abrir (I-18), así que no hay migración en bloque; es decisión de diseño, y una migración tendría que recorrer todas las cabeceras.
2. **Doble daño.** Una entrada `IDX_TYPE` perdida **junto con** el registro de conteo de su tipo, o un conteo reescrito para coincidir con la entrada perdida, dejan una lectura por `IDX_TYPE` que concuerda consigo misma y responde corta. `verify_units` ve la entrada que falta (UNIT-38) y, si el conteo se reescribió, que no es el de las cabeceras (UNIT-47); la ruta `IDX_PRIMARY` ve además el conteo rebajado.
3. **Un registro de conteo perdido** con sus entradas intactas no es hallazgo (es el caso 1).
4. **Un índice `Stale`** no se compara: solo una lectura sobre un índice `Ready` (marca de agua igual a la secuencia de la instantánea) usa el conteo, porque solo entonces las entradas son exactamente las unidades activas.
5. **Un conteo y una cabecera dañados a la vez** (un tipo cambiado en la cabecera de una unidad) los ve la comprobación de la ruta contra la cabecera, como antes.

## 8. Fixture

`crates/kerno-units/tests/vectors/type-counts-v5/db-legacy-types/` es una base de `kerno_db` cerrada con cuatro unidades (`a/1`, `b/1`, `a/2` activas y una `a/1` archivada), el índice primario y el índice por tipo construidos y `Ready`, tal como las dejaba el escritor **anterior** a esta capa: sin registro `0x73`, marca 1. Se generó con la build de esta capa y quitando después, con el mismo medio de daño que usan las pruebas del crate (`raw_commit`), los registros `0x73` y devolviendo la marca a 1 y la marca de agua de `IDX_META` al último commit (`to_legacy` en `tests/harness/units.rs`); los bytes del escritor antiguo son exactamente esos. `MANIFEST` lista el SHA-256, el tamaño y el nombre de cada fichero. Los bytes no se reproducen entre compilaciones; la integridad la da `MANIFEST`. Se regenera con `cargo test --release -p kerno-units --all-features --test type_counts -- --ignored regenerate_fixture`.

Con esta capa, ninguna build puede escribir de una vez una base de capa 2, 3 o 4 que tenga unidades: las pruebas de las capas anteriores que construyen una base en memoria la dejan en su capa con `to_legacy`, y los directorios de [derived-v2](units-v2.md), public-ids-v3 y rel-counts-v4 siguen siendo los escritos por las builds de su época.

## 9. Historial

| Fecha | Cambio |
|---|---|
| 2026-11-14 | P5: primera versión (registro `0x73`, marca 5, UNIT-47 y UNIT-48). |
