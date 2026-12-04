use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;
use laravel::db;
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

#[tokio::main(flavor = "current_thread")]
async fn main() -> laravel::Result<()> {
    run().await
}

fn application() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("CACHE_STORE", "memory"),
        ])
        .create()
}

async fn seed_posts() -> laravel::Result<()> {
    db::query!(
        "create table posts (id integer primary key, title text not null, published boolean not null)"
    )
    .statement()
    .await?;

    db::query!("insert into posts values (1, 'Original title', true), (2, 'Draft', false)")
        .insert()
        .await?;

    Ok(())
}

async fn run() -> laravel::Result<()> {
    application()
        .scope(async || {
            seed_posts().await?;

            let reads = Arc::new(AtomicUsize::new(0));
            let observed = Arc::clone(&reads);

            db::listen(move |query| {
                if query.sql.starts_with("select ") {
                    observed.fetch_add(1, Ordering::Relaxed);
                }
            });

            let published = || Post::query().filter(Post::published.eq(true));

            let direct = published().get().await?;

            assert_eq!(direct.len(), 1);
            assert_eq!(direct[0].title, "Original title");
            assert_eq!(reads.load(Ordering::Relaxed), 1);
            println!("Without cache: 1 SQL read, {}", direct[0].title);

            let cold = published().cache_for(60).get().await?;

            assert_eq!(cold[0].title, "Original title");
            assert_eq!(reads.load(Ordering::Relaxed), 2);
            println!("Cache miss:    1 SQL read, {}", cold[0].title);

            db::query!("update posts set title = 'New title' where id = 1")
                .update()
                .await?;

            let warm = published().cache_for(60).get().await?;

            assert_eq!(warm[0].title, "Original title");
            assert_eq!(reads.load(Ordering::Relaxed), 2);
            println!("Cache hit:     0 SQL reads, {}", warm[0].title);

            let fresh = published().cache_for(60).dont_cache().get().await?;

            assert_eq!(fresh[0].title, "New title");
            assert_eq!(reads.load(Ordering::Relaxed), 3);
            println!("Cache bypass:  1 SQL read, {}", fresh[0].title);

            let still_cached = published().cache_for(60).get().await?;

            assert_eq!(still_cached[0].title, "Original title");
            assert_eq!(reads.load(Ordering::Relaxed), 3);

            Ok(())
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use laravel::model::Model;

    #[tokio::test]
    async fn plain_cached_and_bypassed_reads() -> laravel::Result<()> {
        run().await
    }

    #[tokio::test]
    async fn distinct_bindings_and_model_connections_survive_a_cache_hit() -> laravel::Result<()> {
        application()
            .scope(async || {
                seed_posts().await?;

                let published = || Post::query().filter(Post::published.eq(true));
                let drafts = || Post::query().filter(Post::published.eq(false));

                assert_eq!(published().to_sql()?.text(), drafts().to_sql()?.text());

                let native = published().get().await?;
                let cached = published().cache_for(60);

                cached.get().await?;
                assert_eq!(drafts().cache_for(60).get().await?[0].title, "Draft");

                let hit = cached.get().await?;

                assert_eq!(hit[0].title, "Original title");

                assert_eq!(
                    hit[0].__connection().name(),
                    native[0].__connection().name()
                );

                assert!(hit[0].__connection().name().is_some());

                Ok(())
            })
            .await
    }

    #[tokio::test]
    async fn transactional_writer_and_locking_reads_bypass_a_warm_entry() -> laravel::Result<()> {
        application()
            .scope(async || {
                seed_posts().await?;

                let post = || Post::query().filter(Post::id.eq(1));
                let cached = post().cache_for(60);

                assert_eq!(cached.get().await?[0].title, "Original title");

                let result: laravel::Result<()> = db::transaction(async |_| {
                    db::query!("update posts set title = 'Temporary' where id = 1")
                        .update()
                        .await?;

                    assert_eq!(cached.get().await?[0].title, "Temporary");

                    Err(laravel::Error::msg("roll back the example transaction"))
                })
                .await;

                assert_eq!(
                    result.unwrap_err().to_string(),
                    "roll back the example transaction"
                );

                db::query!("update posts set title = 'New title' where id = 1")
                    .update()
                    .await?;

                assert_eq!(
                    post().use_write_connection().cache_for(60).get().await?[0].title,
                    "New title"
                );

                assert_eq!(
                    post().lock_for_update().cache_for(60).get().await?[0].title,
                    "New title"
                );

                assert_eq!(cached.get().await?[0].title, "Original title");

                Ok(())
            })
            .await
    }
}
