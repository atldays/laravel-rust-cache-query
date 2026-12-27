# Laravel Rust Cache Query

[![Latest Version on crates.io](https://img.shields.io/crates/v/laravel-rust-cache-query.svg?logo=rust&style=for-the-badge&label=crates.io)](https://crates.io/crates/laravel-rust-cache-query)
[![Total Downloads](https://img.shields.io/crates/d/laravel-rust-cache-query.svg?style=for-the-badge&color=blue)](https://crates.io/crates/laravel-rust-cache-query)
[![API Documentation](https://img.shields.io/docsrs/laravel-rust-cache-query.svg?style=for-the-badge&label=docs.rs)](https://docs.rs/laravel-rust-cache-query)
[![CI](https://img.shields.io/github/actions/workflow/status/atldays/laravel-rust-cache-query/release.yml?branch=main&style=for-the-badge&label=CI)](https://github.com/atldays/laravel-rust-cache-query/actions/workflows/release.yml)
[![MIT License](https://img.shields.io/badge/License-MIT-yellow.svg?style=for-the-badge)](LICENSE.md)

Cache the results of Laravel Rust model and table queries with `cache_for()`.
Each query can set its lifetime, choose a Laravel cache store, and invalidate
related entries by tag. The package also supports caching relationship queries
and coordinating concurrent misses with Laravel's cache locks.

## Installation

Requires Rust 1.99 or later and Laravel Rust 0.7.0.

```sh
cargo add laravel-rust-cache-query
```

Use `laravel-rust-cache-query` in Cargo and `laravel_cache_query` in Rust imports.
SQLite is enabled by default. Select the database and cache features your
application uses.

| Feature | Enables |
| --- | --- |
| `database-sqlite` | SQLite support |
| `database-postgres` | PostgreSQL support |
| `database-mysql` | MySQL support |
| `redis` | Laravel's Redis cache store |

For an application using PostgreSQL and Redis, install with these features.

```sh
cargo add laravel-rust-cache-query --no-default-features --features database-postgres,redis
```

## Using the Query Cache

Implement `QueryCacheable` on each model you want to cache and derive
`serde::Deserialize`. Laravel's `#[model]` macro supplies `Serialize`.

```rust
use laravel::model::model;
use laravel_cache_query::{CacheQuery, QueryCacheable};
use serde::Deserialize;

#[model]
#[derive(Deserialize)]
struct Post {
    id: i64,
    title: String,
    published: bool,
}

impl QueryCacheable for Post {}
```

Start with the same Laravel query in each case.

```rust
let published = || Post::query().filter(Post::published.eq(true));

let direct = published().get().await?;
let cached = published().cache_for(60).get().await?;
let fresh = published().cache_for(60).dont_cache().get().await?;
```

The first cached read runs SQL and stores the result. A repeat of the same
cached query can return the stored result until it expires or is invalidated.
`dont_cache()` reads from the database and leaves the existing cache entry
available for the next cached read.

Put native clauses before `cache_for()`. Use
`.query(|query| query.order_by(Post::id))` to add clauses after configuring
the cache. Override `QueryCacheable::query_cache_options()` to define model
defaults used by `Post::query().cached()`. The default implementation adds
the model's Rust type name as a base tag. Set your own base tags in an
override when you want a different invalidation policy.

### Cached Projections and Scalar Results

Table queries use the same `CacheQuery` trait. Pass the result type for
operations where Rust needs it.

```rust
use laravel::db::{self, col};
use laravel_cache_query::CacheQuery;

let posts = db::table("posts")
    .filter(col("published").eq(true))
    .order_by("id")
    .cache_for(60)
    .cache_tags(["posts"]);

let titles = posts.pluck::<String>("title").await?;
let titles_by_id = posts.pluck_keyed::<i64, String>("title", "id").await?;
let exists = posts.exists().await?;
let count = posts.count().await?;
```

`pluck_keyed()` returns an ordered list of key-value pairs. The last row for a
repeated key supplies its value. `exists()` and `doesnt_exist()` share an entry
for the boolean result. Cache keys account for the connection, SQL, bindings,
operation, and projection. Typed reads preserve values such as `false`, zero,
SQL `NULL`, and PostgreSQL `Decimal`.

### Supported Operations

| Operation | Caching behavior |
| --- | --- |
| `get()`, `first()`, `first_or_fail()`, `find()`, model `find_many()`, `sole()` | Cache typed rows and preserve missing or multiple-record errors. |
| `value()`, `pluck()`, `pluck_keyed()`, `count()`, `sum()`, `avg()`, `min()`, `max()` | Cache the requested scalar, projection, or aggregate. |
| `exists()`, `doesnt_exist()` | Share a cached boolean. |
| `paginate()`, `simple_paginate()` | Cache page rows independently. The full paginator shares the total across pages. |
| `cursor_paginate()` | Cache each page. Start with `None` and navigate with the returned `next_cursor` or `previous_cursor`. |
| `chunk()`, `lazy()`, `chunk_by_id()`, `lazy_by_id()` | Cache each batch. Offset reads require an order. Keyset reads use the model key or a selected unique column and a key extractor for table queries. |
| `cursor()` | Stream rows directly from the database. |

## Cache Configuration

The package uses the application's default Laravel cache store.
`cache_store("redis")` selects a configured named store, and
`cache_repository(repository)` accepts a Laravel cache repository.
See [Laravel Rust cache configuration](https://laravel.com/rust/docs/cache) for store setup.

| Setting | Behavior |
| --- | --- |
| `cache_for(60)` | Cache for 60 seconds. |
| `cache_for(duration)` or `cache_for(expires_at)` | Accept a `Duration` or an absolute `SystemTime`. A zero or expired lifetime bypasses caching. |
| `cache_forever()` | Use a long-lived TTL. The default is ten years and can be adjusted with `CacheOptions::forever_ttl()`. |
| `dont_cache()` | Read the database and leave any existing cache entry intact. |
| `cache_tags()`, `append_cache_tags()` | Replace or append query tags. `cache_base_tags()` sets the base tags. |
| `cache_prefix()`, `cache_scope()` | Separate result keys with a prefix, or isolate both result keys and tag invalidation with a scope. |
| `with_plain_key(true)` | Include SQL and bound values in the visible key. The default hashed key keeps those values out of the key text. |

### Tag Invalidation

```rust
let posts = Post::query().cache_for(300).cache_tags(["published"]);

let rows = posts.get().await?;
posts.flush_query_cache().await?;
```

A tag flush changes its generation. A result that was being filled under the
previous generation stays unreachable. For the default store and scope, call
`flush_tags(&["published"])`. Use `flush_tags_in()` for a named store or reuse
your `CacheOptions` for a custom scope or repository. A table query needs an
explicit tag for a tag-based flush. `select_sub()` also inherits the tags of
the supplied scalar subquery into the outer query's store and scope.

Register `flush_on_write::<Post>(events)` in `Application::with_events` to
invalidate tags on model creates, updates, and deletes. The listener uses the
model's configured store and scope and runs the flush after commit. Use
`flush_after_commit(options, tags)` for bulk writes, raw SQL, or changes that
affect additional scopes.

### Cache Stampede Protection

```rust
use laravel_cache_query::{CacheLockOptions, CacheQuery};

let posts = Post::query()
    .filter(Post::published.eq(true))
    .cache_for(300)
    .cache_store("redis")
    .cache_lock(CacheLockOptions::default())
    .get()
    .await?;
```

`cache_lock()` coordinates concurrent misses using the configured Laravel
store. The default lease is 30 seconds and the default wait is 5 seconds.
A waiting caller checks the cache again after acquiring the lock. Cache hits
skip locking. For coordination between processes, use a shared store with
atomic locks, such as Redis. Cache, database, and lock errors propagate to
the caller.

`without_cache_lock()` turns off locking for a query. For computed values
outside the query builder, use `CacheOptions::remember("report:42", || async { ... })`
with the same lifetime, tags, and lock options.

## Relationship Caching

Add relationship loaders after configuring the cache. `with()` loads
relationships through Laravel on both a root hit and a miss.
`with_cached()` caches related reads separately and inherits the root query's
cache options. Use `with_cached_using()` to add relation filters or override its
cache options. Cold reads of an ordinary relation run one related query per
parent. Eager reads of typed join rows use Laravel's loader to retain pivot
fields.

```rust
use laravel_cache_query::{CacheOptions, CacheQuery, RelationCacheExt};

let authors = Author::query()
    .cache_for(60)
    .with_cached(Author::posts)
    .get()
    .await?;

let authors = Author::query()
    .cache_for(60)
    .with_cached_using(Author::posts, |posts| posts.cache_for(300))
    .get()
    .await?;

let posts = Author::posts
    .cached_for(&author, CacheOptions::default().cache_for(300))
    .get()
    .await?;
```

Use `JoinCacheExt::get_cached_joined()` to cache a direct many-to-many read
that includes typed pivot fields. Use `invalidate_after(options, tags, write)`
around native pivot writes such as attach, detach, sync, or a join row update.
The tag flush runs after a successful commit and is discarded on rollback.

### Polymorphic Relationships

Use `MorphCacheExt` to set common options for a `MorphTo` relation and
override them per target type. Registered targets are grouped by connection
and type. Targets without a registered policy use Laravel's native query.

```rust
use laravel_cache_query::{CacheOptions, CacheQuery, MorphCacheExt};

let commentable = Comment::commentable
    .cached_morph(CacheOptions::default().cache_for(60))
    .for_type::<Post, _>(|posts| {
        posts.query(|query| query.filter(Post::published.eq(true))).dont_cache()
    })
    .for_type::<Article, _>(|articles| articles.cache_for(300));

let comments = Comment::query()
    .cache_for(30)
    .with_cached_morph(commentable)
    .get()
    .await?;
```

## Laravel Rust Compatibility

Queries in an active transaction, queries with a row lock or a forced writer
route, and queries using a read replica or a standalone connection handle go
directly to the database.
Model and row types must round-trip the cached fields through Serde.

Attach relationship loaders through the cached query's `with()`,
`with_cached()`, or `with_cached_using()` methods. Laravel Rust keeps the
native builder's eager loading configuration private. The adapter reads private
execution settings through the builder's debug representation and uses an
after-commit probe to detect transactions. Recheck these behaviors when
upgrading Laravel Rust.

See the [Laravel Rust 0.7 upgrade guide](https://github.com/laravel/rust-framework/blob/v0.7.0/docs/upgrade.md#v0-7-0)
for framework changes.

Laravel Rust 0.6 changed some inferred table names. If your model uses the
existing `feedbacks` table, declare `#[model(table = "feedbacks")]` on
`Feedback` to keep that mapping. See the
[Laravel Rust 0.6 upgrade guide](https://github.com/laravel/rust-framework/blob/v0.6.0/docs/upgrade.md#v0-6-0).

If your PostgreSQL or SQLite database contains uppercase ULIDs, migrate the
keys and their references to lowercase when upgrading from before Laravel Rust 0.4. See the
[Laravel Rust 0.4 upgrade guide](https://github.com/laravel/rust-framework/blob/4271251a0a4839c8698088f9e2f2137289a86450/docs/upgrade.md#v0-4-0).

## License

Released under the [MIT license](LICENSE.md).
