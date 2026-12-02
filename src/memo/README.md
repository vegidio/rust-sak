# `memo` module

Memoization with pluggable storage: keep the result of an expensive call around for a while — in memory, on disk, or both — and don't compute it twice. Everything here is **synchronous**; the optional `memo-async` feature adds an `async` variant of the one method that runs your computation.

## Enabling

The module is gated behind the `memo` Cargo feature:

```toml
[dependencies]
rust-sak = { version = "2", features = ["memo"] }
```

Add `memo-async` for [`get_or_compute_async`](#the-async-variant). It enables `memo` for you, and pulls in Tokio:

```toml
rust-sak = { version = "2", features = ["memo-async"] }
```

> This feature needs no toolchain beyond a Rust compiler — no C compiler, no downloads. The disk tier is [`redb`](https://crates.io/crates/redb), which is pure Rust.

## What it does

Wrap a computation that is expensive to repeat — an HTTP request, a database query, a hardware probe that shells out — and `Memo` will:

- **Cache the result** under a key you choose, for as long as the TTL you give it.
- **Deduplicate concurrent calls.** If ten threads ask for the same missing key at once, the computation runs once and all ten get that result.
- **Persist between runs**, if you pick a disk-backed store.

## Public API

| Function                 | Signature                                                   | What it does                                         |
|--------------------------|-------------------------------------------------------------|------------------------------------------------------|
| `Memo::memory`           | `fn(CacheOpts) -> Result<Memo>`                             | A cache held entirely in memory.                     |
| `Memo::disk`             | `fn(impl AsRef<Path>, CacheOpts) -> Result<Memo>`           | A cache backed by `memo.redb` in a directory.        |
| `Memo::disk_file`        | `fn(impl AsRef<Path>, CacheOpts) -> Result<Memo>`           | A cache backed by a database file you name.          |
| `Memo::memory_disk`      | `fn(impl AsRef<Path>, CacheOpts, Duration) -> Result<Memo>` | Memory in front of disk, with promotion.             |
| `Memo::memory_disk_file` | `fn(impl AsRef<Path>, CacheOpts, Duration) -> Result<Memo>` | Memory in front of a database file you name.         |
| `get_or_compute`         | `fn(&str, Duration, F) -> Result<T>`                        | The cached value, or `compute`'s, cached.            |
| `get_bytes`              | `fn(&str) -> Result<Option<Vec<u8>>>`                       | The raw bytes under a key.                           |
| `set_bytes`              | `fn(&str, &[u8], Duration) -> Result<()>`                   | Writes raw bytes under a key.                        |
| `remove`                 | `fn(&str) -> Result<bool>`                                  | Removes a key; whether a live entry was removed.     |
| `retain`                 | `fn(impl FnMut(&str) -> bool) -> Result<usize>`             | Keeps only the keys accepted; how many were removed. |
| `clear`                  | `fn() -> Result<usize>`                                     | Removes every entry and returns the disk space.      |
| `path`                   | `fn() -> Option<&Path>`                                     | The backing directory, or `None` for memory-only.    |
| `cleanup`                | `fn() -> Result<()>`                                        | Reclaims the space expired entries hold.             |
| `flush`                  | `fn() -> Result<()>`                                        | Makes every deferred disk write durable.             |
| `key_from`               | `fn(impl IntoIterator<Item = impl Serialize>) -> String`    | A deterministic key from several values.             |

## Choosing a store

|                     | Survives restart | Speed          | Use it when                                                     |
|---------------------|------------------|----------------|-----------------------------------------------------------------|
| `Memo::memory`      | No               | Fastest        | Data is hot, cheap to recompute, and one process owns it        |
| `Memo::disk`        | Yes              | Disk-bound     | Results are expensive and must outlive the process              |
| `Memo::memory_disk` | Yes              | Fast on repeat | The usual pick: memory in front, disk behind it                 |

### Opening the same directory twice is safe

The database takes an exclusive file lock, so a second open of a directory would normally fail — with an error indistinguishable from *another process* holding it. `Memo::disk` and `Memo::memory_disk` therefore hand back the store this process already has open rather than trying to open it again:

```rust
# use rust_sak::memo::{CacheOpts, Memo};
# fn run() -> Result<(), Box<dyn std::error::Error>> {
let first = Memo::disk("/var/cache/myapp", CacheOpts::new())?;
let second = Memo::disk("/var/cache/myapp", CacheOpts::new())?;   // the same store, not a second one
# Ok(())
# }
```

That matters for anything whose setup can run twice: a library re-initialised without being torn down, a desktop app whose UI reloads while the backend keeps running, a test that opens a fixture per case. Directories are matched **after resolving symlinks**, so two links to one directory collide as they should. Sizing comes from whichever call opens the store; a caller handed an existing one gets its sizing.

### Naming the database file

`Memo::disk` and `Memo::memory_disk` keep their database in a file called `memo.redb` inside the directory you give them. To choose the file yourself, use `Memo::disk_file` or `Memo::memory_disk_file`, which create the file and its directory if needed:

```rust
# use rust_sak::memo::{CacheOpts, Memo};
# fn run() -> Result<(), Box<dyn std::error::Error>> {
let thumbnails = Memo::disk_file("/var/cache/myapp/thumbnails.redb", CacheOpts::new())?;
let probes = Memo::disk_file("/var/cache/myapp/probes.redb", CacheOpts::new())?;   // a separate store
# Ok(())
# }
```

Two files in one directory are two separate stores, and opening one file twice shares a store exactly as opening one directory twice does. `path` still reports the **directory** that holds the file.

The store closes when the last handle is dropped — there is no `close`. Handles share the store but not the deduplication, so prefer cloning a `Memo` over constructing a second one for the same directory.

### Memory + disk

Reads try memory first and fall back to disk; a disk hit is copied back into memory for `promote_ttl`, or for the entry's own remaining lifetime if that is shorter. Writes go to both tiers.

```rust
# use std::time::Duration;
# use rust_sak::memo::{CacheOpts, Memo};
# fn run() -> Result<(), Box<dyn std::error::Error>> {
let memo = Memo::memory_disk("/var/cache/myapp", CacheOpts::new(), Duration::from_secs(3600))?;
# Ok(())
# }
```

`promote_ttl` is independent of the TTL passed to `get_or_compute`. Pass `Duration::ZERO` to disable promotion, in which case disk hits are served without being cached in memory.

## Types

### `CacheOpts`

A consuming builder, and `Copy`. The two sizes are hints, clamped to whatever the engine accepts, so no value here can stop a store from opening. The two flush settings set how often a disk write is made durable; see [Durability](#durability-and-deferred-writes).

| Method           | Default   | Notes                                                                                     |
|------------------|-----------|-------------------------------------------------------------------------------------------|
| `max_entries`    | 10,000    | Sizes the memory tier. The disk tier has nothing to map it onto and **ignores it**.       |
| `max_capacity`   | 1 GiB     | A real byte ceiling in memory; on disk it sizes the read cache, **not the directory**.    |
| `flush_every`    | 1         | A disk write is made durable at least every this many writes. The memory tier ignores it. |
| `flush_interval` | 0 (never) | A disk write is also made durable once this long has passed since the last durable one.   |

Passing `0` to `max_entries`, `max_capacity` or `flush_every` restores its default. **The disk cache is not size-bounded** — use TTLs and `cleanup` to keep it in check, and don't read `max_capacity(512 << 20)` as "this directory stays under 512 MiB".

### `KeyBuilder` and `key_from`

`key_from` hashes a sequence of serializable values into one key, so you don't hand-format strings:

```rust
use rust_sak::memo::key_from;

let key = key_from(["search", "shoes", "page-2"]);

assert_eq!(key, key_from(["search", "shoes", "page-2"]));
assert_ne!(key, key_from(["shoes", "search", "page-2"]));
```

Order matters, and parts are NUL-separated so `["ab", "c"]` and `["a", "bc"]` do not collide. Use `KeyBuilder` when the parts are not all the same type:

```rust
use rust_sak::memo::KeyBuilder;

let key = KeyBuilder::new().part("user").part(&42_u32).part(&true).finish();
```

A part that cannot be serialized contributes a marker derived from its type rather than being dropped, so it still separates one key from another. Prefer a struct, a tuple or a `BTreeMap` for map-shaped parts — a `HashMap` serializes in its own randomized iteration order, so it produces a **different key on every run**.

## Errors

Fallible calls return `memo::Result<T>`, aliasing `Result<T, MemoError>`:

- `Compute` — the computation failed. Held behind an `Arc` so every caller that joined the same in-flight computation gets that exact error instance.
- `ComputeAbandoned` — the caller computing this key went away before publishing a usable result: it panicked, its future was dropped, or what it published could not be read back.
- `Encode` — the value could not be encoded for storage.
- `Io` — the cache directory could not be created or resolved.
- `NotAdmitted` — the cache declined the write. Nothing is lost but a future hit.
- `Storage` — the database could not be opened, read, written or compacted.

Note what is **not** an error. A store that fails to read is a miss; an entry that cannot be decoded is a miss; and a cache write that fails does not stop `get_or_compute` returning the value it just computed. A broken cache degrades to no cache rather than breaking the call path — so only `get_bytes`, `set_bytes`, `cleanup` and the constructors surface `Storage`.

## Usage

### The basic shape

```rust
use std::time::Duration;
use rust_sak::memo::{CacheOpts, Memo};

let memo = Memo::memory(CacheOpts::new())?;

// "probing..." prints once: the second call is served from cache until the TTL runs out.
for _ in 0..2 {
    let cores: usize = memo.get_or_compute("cpu:cores", Duration::from_secs(300), || {
        println!("probing...");
        Ok::<_, std::convert::Infallible>(probe_cores())
    })?;

    assert_eq!(cores, 8);
}

fn probe_cores() -> usize { 8 }
# Ok::<(), Box<dyn std::error::Error>>(())
```

The type comes from the computation, so you get a real `Vec<Product>` back rather than an `Any` to downcast.

### The async variant

With the `memo-async` feature, `get_or_compute_async` takes a computation that is itself a future:

```rust
# use std::time::Duration;
# use rust_sak::memo::{CacheOpts, Memo};
# async fn run() -> Result<(), Box<dyn std::error::Error>> {
# async fn featured_products() -> Result<Vec<String>, std::convert::Infallible> { Ok(vec![]) }
let memo = Memo::memory(CacheOpts::new())?;

let products: Vec<String> = memo
    .get_or_compute_async("products:featured", Duration::from_secs(3600), || async {
        featured_products().await
    })
    .await?;
# Ok(())
# }
```

Both methods share one in-flight table, so a sync and an async caller racing on the same key still compute it once. Two things are worth knowing:

- **`get_or_compute` blocks.** Calling it from inside an async task can park a runtime worker for as long as the computation takes. Use `get_or_compute_async` there, or `tokio::task::spawn_blocking`.
- **Cancellation is honoured.** Dropping the future — under `tokio::time::timeout`, say — releases every caller waiting on it with `ComputeAbandoned` rather than stranding them. A disk-backed cache reaches its store through `spawn_blocking`, so it needs a Tokio runtime; a memory-only one does not.

### Raw bytes

`get_bytes` and `set_bytes` drive the store directly, for callers that have already encoded their own values. They are transparent: bytes written come back exactly, with none of the framing `get_or_compute` adds.

```rust
# use std::time::Duration;
# use rust_sak::memo::{CacheOpts, Memo};
# fn run() -> Result<(), Box<dyn std::error::Error>> {
let memo = Memo::memory(CacheOpts::new())?;

memo.set_bytes("thumbnail:42", b"\x89PNG...", Duration::from_secs(600))?;
let cached: Option<Vec<u8>> = memo.get_bytes("thumbnail:42")?;
# Ok(())
# }
```

### Removing entries

`remove` drops one key from every tier and says whether a live entry was there. `retain` is the bulk form, for a cache whose keys can go stale: it asks a predicate about each live key once, in no promised order, and removes the ones it refuses — together with every expired entry — in a single durable transaction on disk. It returns how many live entries the predicate refused.

```rust
# use std::time::Duration;
# use rust_sak::memo::{CacheOpts, Memo};
# fn run() -> Result<(), Box<dyn std::error::Error>> {
let memo = Memo::memory(CacheOpts::new())?;
memo.set_bytes("v1:report", b"old", Duration::MAX)?;
memo.set_bytes("v2:report", b"new", Duration::MAX)?;

assert!(memo.remove("v2:report")?);
assert_eq!(memo.retain(|key| !key.starts_with("v1:"))?, 1);
# Ok(())
# }
```

On disk both are committed durably, whatever `flush_every` asks, and a `retain` that removes nothing writes nothing. Neither compacts the file — `cleanup` does that — and neither touches a computation already in flight, so a `get_or_compute` of a key being removed may still publish its value afterwards.

`clear` empties the cache outright, on every tier, and returns how many live entries it removed. Unlike `retain`, it also compacts the disk file at once, so the space comes back now rather than at the next open; a `cleanup` already running is waited for rather than skipped. Clearing an empty cache writes and compacts nothing.

### TTL, expiry and disk space

A TTL of `Duration::MAX` — or any TTL whose deadline would overflow the clock — **never expires**, on every tier and across reopens of a disk cache. Use it for entries that are invalidated by their key rather than by time.

Expired entries are never served: once the TTL passes, the entry reads as a miss and the computation runs again. Reclaiming the *space* on disk is a separate matter — a disk-backed cache sweeps once in the background when it opens, and `cleanup` forces one at a moment of your choosing:

```rust
# use rust_sak::memo::Memo;
# fn run(memo: &Memo) {
if let Err(err) = memo.cleanup() {
    eprintln!("cache cleanup failed: {err}");
}
# }
```

It is safe to call at any time, is a no-op on a memory-only cache, and a call made while another sweep is running returns immediately rather than queueing. Prefer a quiet moment: when the sweep actually deletes something it goes on to compact, and compaction briefly excludes readers while it rewrites the file. A sweep that finds nothing to delete skips compaction entirely, so opening a healthy cache costs nothing.

### Durability and deferred writes

By default every disk write is **durable**: it is forced to disk before `set_bytes` or `get_or_compute` returns. That costs an fsync per write, and the database admits one writer at a time, so a burst of writes from many threads queues behind every one of those fsyncs — several milliseconds each on a typical SSD.

When you write in bulk, defer it. `flush_every(n)` makes only every `n`th write durable, and `flush_interval(t)` also makes one durable once `t` has passed since the last; whichever comes first wins:

```rust
use std::time::Duration;
use rust_sak::memo::{CacheOpts, Memo};

let dir = tempfile::tempdir()?;
let opts = CacheOpts::new().flush_every(64).flush_interval(Duration::from_secs(1));
let memo = Memo::disk(dir.path(), opts)?;

for index in 0..1_000 {
    memo.set_bytes(&format!("frame:{index}"), b"...", Duration::from_secs(3600))?;
}

// Every write above is readable already; this forces the deferred ones to disk.
memo.flush()?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

The writes in between are still committed, so they are **readable at once** — only forcing them to disk is deferred. A durable write persists every deferred one before it. What that buys and what it costs:

- **Bulk writes get much cheaper.** In this crate's benchmark, 9,000 writes from a thread pool took about 1.2 s with `flush_every(64)`, against about 42 s with every write durable.
- **A hard kill loses the deferred writes.** A process killed without unwinding (SIGKILL, or a default Ctrl+C) loses at most the writes since the last durable one; the next open recovers to that point. For a cache that is one recomputation per lost entry.
- **The interval is checked only when a write happens.** There is no timer thread, so a store that goes quiet keeps its deferred writes until the next write, a `flush`, or the drop below.
- **Dropping the last handle makes them durable,** with one final commit before the store closes. A failure there cannot be reported, so call `flush` yourself when you need to know it worked.
- **`flush` sets a durability point on demand** — after a batch, say. It is a no-op when nothing is deferred and for a memory-only cache.
- **`clear` is durable too,** like `remove` and `retain`: its removal is committed durably whatever `flush_every` asks, and persists every deferred write before it.

A store's cadence comes from whichever call opens it, like its sizing. A two-tier cache passes the cadence to its disk tier; the memory tier has nothing to make durable.

## Things worth knowing

- **Values are encoded with [`postcard`](https://crates.io/crates/postcard),** so a cached type needs `Serialize` and `Deserialize`. Postcard is compact and fast but **not self-describing**, so each entry carries a small header with a fingerprint of the type it was written for. An entry whose fingerprint doesn't match is a miss rather than garbage — which also means two `get_or_compute` calls of different types can share a cache key safely.
- **The cache is not a data format.** Change a type's shape, move it between modules, or upgrade the compiler, and its entries stop matching and are recomputed. That is the right trade for a cache — a miss costs one recomputation — but don't treat the database file as storage. Raw `set_bytes` entries carry no header and are unaffected.
- **One schema change is not caught: reordering fields of the same type.** The fingerprint is derived from the type's *name*, so swapping two `u64` fields leaves it unchanged while changing what the bytes mean, and a persistent cache written before the swap would decode into the new order silently. Adding or removing a field is caught and recomputed; reordering is not. If you reorder same-typed fields in something you cache on disk, version the key — `key_from(["user", "v2", id])` — so the old entries are simply never asked for again.
- **Errors aren't cached.** If the computation fails, the error goes to every caller waiting on that key and nothing is written. The next call retries.
- **Cache writes are best-effort.** If the store fails to persist a result, `get_or_compute` still returns it.
- **A declined write isn't a failed one.** `NotAdmitted` means the cache dropped the write — a zero TTL, or a value larger than the whole memory budget — rather than that it broke. Nothing is lost but a future hit.
- **Disk deadlines are wall-clock.** They have to survive a restart, which a monotonic clock cannot. A clock jump can therefore expire an entry early or resurrect one briefly; the memory tier uses a monotonic clock and is immune.
- **`path` reports the canonical directory,** so it may differ from the string you passed in, and is `None` for a memory-only cache.
