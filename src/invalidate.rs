use laravel::event::{Dispatcher, Event};
use laravel::model::{Created, Deleted, Updated};

use crate::{CacheOptions, QueryCacheable};

pub async fn flush_tags(tags: &[&str]) -> laravel::Result<()> {
    CacheOptions::default().flush_query_cache(tags).await
}

pub async fn flush_tags_in(store: &str, tags: &[&str]) -> laravel::Result<()> {
    CacheOptions::default()
        .cache_store(store)
        .flush_query_cache(tags)
        .await
}

/// Schedule a tag flush after the commit. Use it after a bulk or pivot write.
pub async fn flush_after_commit(options: CacheOptions, tags: Vec<String>) -> laravel::Result<()> {
    laravel::db::after_commit(move || async move {
        let tags = tags.iter().map(String::as_str).collect::<Vec<_>>();

        options.flush_query_cache(&tags).await
    })
    .await
}

/// Register invalidation for the model's native create, update and delete events.
pub fn flush_on_write<M: QueryCacheable>(events: &mut Dispatcher) {
    events.listen(|event: Event<Created<M>>| async move { flush_model(&event.model).await });
    events.listen(|event: Event<Updated<M>>| async move { flush_model(&event.model).await });
    events.listen(|event: Event<Deleted<M>>| async move { flush_model(&event.model).await });
}

async fn flush_model<M: QueryCacheable>(model: &M) -> laravel::Result<()> {
    let tags = model.query_cache_tags_to_invalidate();

    flush_after_commit(M::query_cache_options(), tags).await
}
