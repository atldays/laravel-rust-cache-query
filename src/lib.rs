//! Opt-in query cache for Laravel Rust models and tables.

mod invalidate;
mod key;
mod laravel_compat;
mod options;
mod page;
mod query;
mod relations;
mod store;
mod tags;

pub use invalidate::{flush_after_commit, flush_on_write, flush_tags, flush_tags_in};
pub use options::{CacheLifetime, CacheLockOptions, CacheOptions};
pub use page::CursorPage;
pub use query::{CacheQuery, CachedQuery, QueryCacheable};
pub use relations::{CachedMorph, JoinCacheExt, MorphCacheExt, RelationCacheExt};
