#![cfg(feature = "database-sqlite")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use futures_util::TryStreamExt;
use laravel::cache;
use laravel::config::cache::StoreConfig;
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, col};
use laravel::model::{
    BelongsToMany, HasMany, MorphKey, MorphTo, MorphToMany, MorphType, create, join_row, joined,
    model, morph, update,
};
use laravel::{Application, Error};
use laravel_cache_query::{
    CacheLockOptions, CacheOptions, CacheQuery, JoinCacheExt, MorphCacheExt, QueryCacheable,
    RelationCacheExt, flush_on_write,
};
use serde::Deserialize;

#[model]
#[derive(Deserialize)]
struct Post {
    id: i64,
    author_id: i64,
    title: String,
    score: i64,
    live: bool,
    note: Option<String>,
    #[morph_to_many(Tagging::taggable)]
    tags: MorphToMany<Tag, Tagging>,
}

impl QueryCacheable for Post {}

#[morph]
enum Taggable {
    Post(Post),
}

#[join_row(table = "taggings")]
#[derive(Deserialize)]
struct Tagging {
    taggable: MorphKey<Taggable>,
    pinned: bool,
}

#[model]
#[derive(Deserialize)]
struct Tag {
    id: i64,
    label: String,
}

impl QueryCacheable for Tag {}

#[model]
#[derive(Deserialize)]
struct Article {
    id: i64,
    title: String,
}

impl QueryCacheable for Article {}

#[morph]
#[derive(Deserialize)]
enum Commentable {
    Post(Post),
    Article(Article),
}

#[model]
#[derive(Deserialize)]
struct Comment {
    id: i64,
    commentable_type: Option<MorphType<Commentable>>,
    commentable_id: Option<i64>,
    #[morph_to]
    commentable: MorphTo<Option<Commentable>>,
}

impl QueryCacheable for Comment {}

#[model]
#[derive(Deserialize)]
struct Author {
    id: i64,
    name: String,
    #[has_many]
    posts: HasMany<Post>,
    #[belongs_to_many]
    roles: BelongsToMany<Role>,
}

impl QueryCacheable for Author {}

#[model]
#[derive(Deserialize)]
struct Role {
    id: i64,
    label: String,
}

impl QueryCacheable for Role {}

fn app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(|cfg, _| {
            cfg.database.default = "main".into();

            for name in ["main", "other"] {
                let mut connection = ConnectionConfig::new("sqlite::memory:");

                connection.max_connections = 1;
                cfg.database.add_connection(name, connection);
            }

            cfg.cache.add_store("memory", StoreConfig::Memory);
            cfg.cache.add_store("secondary", StoreConfig::Memory);
            cfg.cache.default = "memory".into();
        })
        .with_events(|events, _| {
            flush_on_write::<Post>(events);
            flush_on_write::<Article>(events);
        })
        .create()
}

async fn seed() -> laravel::Result<()> {
    let connection = db::default_connection()?;

    for sql in [
        "create table posts (id integer primary key, author_id bigint, title text, score bigint, live boolean, note text)",
        "insert into posts values (1, 1, 'one', 5, true, NULL), (2, 1, 'two', 0, false, 'a'), (3, 2, 'three', 7, true, 'b')",
        "create table authors (id integer primary key, name text)",
        "insert into authors values (1, 'Ada'), (2, 'Grace')",
        "create table roles (id integer primary key, label text)",
        "insert into roles values (1, 'editor'), (2, 'viewer')",
        "create table author_role (author_id bigint, role_id bigint)",
        "insert into author_role values (1, 1)",
        "create table tags (id integer primary key, label text)",
        "insert into tags values (1, 'rust'), (2, 'laravel')",
        "create table taggings (taggable_type text, taggable_id bigint, tag_id bigint, pinned boolean)",
        "insert into taggings values ('post', 1, 1, false)",
        "create table articles (id integer primary key, title text)",
        "insert into articles values (1, 'article')",
        "create table comments (id integer primary key, commentable_type text, commentable_id bigint)",
        "insert into comments values (1, 'post', 1), (2, 'post', 2), (3, 'article', 1)",
    ] {
        connection.query(sql).statement().await?;
    }

    Ok(())
}

fn selects() -> Arc<AtomicUsize> {
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = reads.clone();

    db::listen(move |info| {
        if info.sql.starts_with("select ") {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    });

    reads
}

#[tokio::test]
async fn basic_terminals_and_native_result_shapes() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;

            let post = Post::query().filter(Post::id.eq(1)).cache_for(60);
            let none = Post::query().filter(Post::id.eq(99)).cache_for(60);
            let posts = Post::query().order_by(Post::id).cache_for(60);
            let reads = selects();

            for _ in 0..2 {
                let start = reads.load(Ordering::SeqCst);

                assert_eq!(post.first_or_fail().await?.title, "one");
                assert_eq!(post.value(Post::note).await?, Some(None));
                assert_eq!(none.value(Post::note).await?, None);
                assert!(!none.exists().await?);
                assert!(none.doesnt_exist().await?);
                assert_eq!(posts.pluck(Post::live).await?, [true, false, true]);
                assert_eq!(posts.count().await?, 3);
                assert_eq!(posts.sum::<i64>(Post::score).await?, Some(12));
                assert_eq!(posts.min::<i64>(Post::score).await?, Some(0));
                assert_eq!(posts.max::<i64>(Post::score).await?, Some(7));
                assert_eq!(posts.avg(Post::score).await?, Some(4.0));
                assert_eq!(posts.find(2).await?.unwrap().title, "two");
                assert_eq!(posts.find_many([1_i64, 3]).await?.len(), 2);
                assert_eq!(post.sole().await?.id, 1);

                assert!(
                    none.first_or_fail()
                        .await
                        .unwrap_err()
                        .is::<laravel::model::ModelNotFound>()
                );

                assert!(
                    posts
                        .sole()
                        .await
                        .unwrap_err()
                        .is::<db::MultipleRecordsFound>()
                );

                assert_eq!(
                    posts
                        .pluck_keyed::<i64, String>(Post::title, Post::author_id)
                        .await?,
                    [(1, "two".into()), (2, "three".into())]
                );

                assert_eq!(none.get().await?.len(), 0);

                if start > 0 {
                    assert_eq!(reads.load(Ordering::SeqCst), start);
                }
            }

            let table = db::table("posts").order_by("id").cache_for(60);

            assert_eq!(table.pluck::<i64>("score").await?, [5, 0, 7]);

            assert_eq!(
                table.value::<String>("title").await?.as_deref(),
                Some("one")
            );

            assert_eq!(
                table
                    .pluck_keyed::<i64, String>("title", "author_id")
                    .await?,
                [(1, "two".into()), (2, "three".into())]
            );

            Ok(())
        })
        .await
}

#[tokio::test]
async fn pages_and_chunks_cache_their_own_boundaries() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;

            let posts = Post::query().order_by(Post::id).cache_for(60);
            let reads = selects();
            let first = posts.paginate(2).page(1).await?;
            let second = posts.paginate(2).page(2).await?;

            assert_eq!(first.total(), 3);

            assert_eq!(
                first.items().iter().map(|post| post.id).collect::<Vec<_>>(),
                [1, 2]
            );

            assert_eq!(second.items()[0].id, 3);
            assert_eq!(reads.load(Ordering::SeqCst), 3);
            assert_eq!(posts.paginate(2).page(2).await?.items()[0].id, 3);
            assert_eq!(reads.load(Ordering::SeqCst), 3);

            let simple = posts.simple_paginate(2).page(1).await?;

            assert!(simple.has_more_pages());
            assert!(!posts.simple_paginate(2).page(2).await?.has_more_pages());

            let first = posts.cursor_paginate(2, None).await?;
            let next = first.next_cursor.as_deref().unwrap();
            let second = posts.cursor_paginate(2, Some(next)).await?;

            assert_eq!(second.items[0].id, 3);
            assert!(second.next_cursor.is_none());

            let warm = reads.load(Ordering::SeqCst);

            assert_eq!(posts.cursor_paginate(2, Some(next)).await?.items[0].id, 3);
            assert_eq!(reads.load(Ordering::SeqCst), warm);

            assert_eq!(
                posts
                    .lazy(2)
                    .map_ok(|post| post.id)
                    .try_collect::<Vec<_>>()
                    .await?,
                [1, 2, 3]
            );

            let warm = reads.load(Ordering::SeqCst);

            assert_eq!(posts.chunk(2).try_collect::<Vec<_>>().await?.len(), 2);
            assert_eq!(reads.load(Ordering::SeqCst), warm);
            assert_eq!(posts.cursor().try_collect::<Vec<_>>().await?.len(), 3);
            assert_eq!(reads.load(Ordering::SeqCst), warm + 1);

            Ok(())
        })
        .await
}

#[tokio::test]
async fn chunk_limits_offsets_and_keys_match_native_pages() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;

            let native = Post::query()
                .order_by(Post::title.desc())
                .offset(1)
                .limit(2);

            let reads = selects();
            let cached = native.clone().cache_for(60);
            let native_pages = native.chunk(1).try_collect::<Vec<_>>().await?;

            assert_eq!(
                native_pages
                    .iter()
                    .map(|page| page[0].id)
                    .collect::<Vec<_>>(),
                [3, 1]
            );

            for _ in 0..2 {
                assert_eq!(
                    cached
                        .lazy(1)
                        .map_ok(|post| post.id)
                        .try_collect::<Vec<_>>()
                        .await?,
                    [3, 1]
                );

                assert_eq!(
                    cached
                        .lazy_by_id(1)
                        .map_ok(|post| post.id)
                        .try_collect::<Vec<_>>()
                        .await?,
                    [2, 3]
                );

                assert_eq!(
                    cached
                        .lazy_by_id_desc(1)
                        .map_ok(|post| post.id)
                        .try_collect::<Vec<_>>()
                        .await?,
                    [2, 1]
                );
            }

            assert_eq!(reads.load(Ordering::SeqCst), 8);

            let rows = db::table("posts")
                .select(["id"])
                .order_by("id")
                .offset(1)
                .limit(2)
                .cache_for(60);

            for _ in 0..2 {
                assert_eq!(rows.lazy::<i64>(1).try_collect::<Vec<_>>().await?, [2, 3]);

                assert_eq!(
                    rows.lazy_by_id(1, "id", true, |id: &i64| *id)
                        .try_collect::<Vec<_>>()
                        .await?,
                    [2, 1]
                );
            }

            assert_eq!(reads.load(Ordering::SeqCst), 12);
            assert!(rows.chunk::<i64>(0).try_next().await.is_err());

            assert!(
                Post::query()
                    .cache_for(60)
                    .chunk(1)
                    .try_next()
                    .await
                    .is_err()
            );

            assert_eq!(reads.load(Ordering::SeqCst), 12);

            Ok(())
        })
        .await
}

#[tokio::test]
async fn subquery_tags_prefix_and_custom_repositories_keep_their_boundaries() -> laravel::Result<()>
{
    app()
        .scope(async || {
            seed().await?;

            let total = db::table("posts")
                .select([col("score").sum()])
                .filter(col("author_id").eq(1))
                .cached()
                .cache_base_tags(["scores"]);

            let scores = db::table("authors")
                .select(["id"])
                .filter(col("id").eq(1))
                .cache_for(60)
                .cache_repository(cache::store("secondary")?)
                .select_sub(total, "total");

            assert_eq!(scores.value::<i64>("total").await?, Some(5));
            assert_eq!(scores.value::<i64>("total").await?, Some(5));

            let reads = selects();

            db::table("posts")
                .filter(col("id").eq(1))
                .update(db::values! { score: 8 })
                .await?;

            assert_eq!(scores.value::<i64>("total").await?, Some(5));

            assert_eq!(
                scores
                    .clone()
                    .cache_prefix("fresh")
                    .with_plain_key(true)
                    .value::<i64>("total")
                    .await?,
                Some(8)
            );

            laravel_cache_query::flush_tags(&["scores"]).await?;
            assert_eq!(scores.value::<i64>("total").await?, Some(5));
            laravel_cache_query::flush_tags_in("secondary", &["scores"]).await?;
            assert_eq!(scores.value::<i64>("total").await?, Some(8));
            assert_eq!(reads.load(Ordering::SeqCst), 2);

            Ok(())
        })
        .await
}

#[tokio::test]
async fn invalidation_is_scoped_and_runs_after_commit() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;

            let posts = Post::query().cache_for(60);

            assert_eq!(posts.count().await?, 3);

            let rolled_back: laravel::Result<()> = db::transaction(async |_| {
                create!(Post {
                    author_id: 1,
                    title: "ghost",
                    score: 9,
                    live: true,
                    note: None
                })
                .await?;

                assert_eq!(posts.count().await?, 4);

                Err(Error::msg("roll back"))
            })
            .await;

            assert!(rolled_back.is_err());
            assert_eq!(posts.count().await?, 3);

            db::transaction(async |_| {
                create!(Post {
                    author_id: 1,
                    title: "committed",
                    score: 9,
                    live: true,
                    note: None
                })
                .await?;

                Ok(())
            })
            .await?;

            assert_eq!(posts.count().await?, 4);

            let mut post = Post::query().find_or_fail(1).await?;

            assert_eq!(posts.find(1).await?.unwrap().title, "one");
            update!(post { title: "renamed" }).await?;
            assert_eq!(posts.find(1).await?.unwrap().title, "renamed");
            assert!(posts.find(2).await?.is_some());

            let removed = Post::query().find_or_fail(2).await?;

            removed.delete().await?;
            assert!(posts.find(2).await?.is_none());

            let a = posts.clone().cache_tags(["report"]).cache_scope("first");

            let b = posts
                .clone()
                .cache_tags(["report"])
                .cache_scope("second")
                .cache_store("secondary");

            assert_eq!(a.count().await?, 3);
            assert_eq!(b.count().await?, 3);
            db::table("posts").filter(col("id").eq(4)).delete().await?;
            a.flush_query_cache().await?;
            assert_eq!(a.count().await?, 2);
            assert_eq!(b.count().await?, 3);
            b.flush_query_cache().await?;
            assert_eq!(b.count().await?, 2);

            Ok(())
        })
        .await
}

#[tokio::test]
async fn registered_database_connections_have_separate_keys() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;

            db::using_connection("other", async {
                seed().await?;

                db::query!("update posts set title = 'other' where id = 1")
                    .update()
                    .await?;

                Ok::<_, Error>(())
            })
            .await?;

            let main = Post::query().filter(Post::id.eq(1)).cache_for(60);

            let other = Post::query()
                .connection("other")
                .filter(Post::id.eq(1))
                .cache_for(60);

            assert_eq!(main.first().await?.unwrap().title, "one");
            assert_eq!(other.first().await?.unwrap().title, "other");

            let reads = selects();

            assert_eq!(other.first().await?.unwrap().title, "other");
            assert_eq!(main.first().await?.unwrap().title, "one");
            assert_eq!(reads.load(Ordering::SeqCst), 0);

            Ok(())
        })
        .await
}

#[tokio::test]
async fn cached_relations_inherit_root_options_and_can_override_ttl() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;

            let authors = Author::query()
                .filter(Author::id.eq(1))
                .cache_for(60)
                .with_cached(Author::posts);

            assert_eq!(authors.first_or_fail().await?.posts.len(), 2);

            let reads = selects();

            assert_eq!(authors.first_or_fail().await?.posts.len(), 2);
            assert_eq!(reads.load(Ordering::SeqCst), 0);

            let authors_with_uncached_posts = Author::query()
                .filter(Author::id.eq(1))
                .cache_for(60)
                .with_cached_using(Author::posts, |posts| posts.cache_for(Duration::ZERO));

            let author = authors_with_uncached_posts.first_or_fail().await?;

            assert_eq!(author.posts.len(), 2);
            assert_eq!(reads.load(Ordering::SeqCst), 1);

            Ok(())
        })
        .await
}

#[tokio::test]
async fn relation_options_are_independent_for_each_morph_type() -> laravel::Result<()> {
    app().scope(async || {
        seed().await?;

        let policy = CacheOptions::default().cache_for(60);

        let morph = Comment::commentable.cached_morph(policy)
            .for_type::<Post, _>(|query| query.query(|builder| builder.filter(Post::live.eq(true))))
            .for_type::<Article, _>(|query| query.dont_cache());

        let comments = Comment::query().order_by(Comment::id).cache_for(60).with_cached_morph(morph.clone());
        let rows = comments.get().await?;

        assert!(matches!(rows[0].commentable.as_ref(), Some(Commentable::Post(post)) if post.title == "one"));
        assert!(rows[1].commentable.is_none());
        assert!(matches!(rows[2].commentable.as_ref(), Some(Commentable::Article(article)) if article.title == "article"));
        assert!(matches!(morph.first(&rows[0]).await?, Some(Commentable::Post(_))));

        db::query!("update articles set title = 'fresh'").update().await?;
        db::query!("update posts set title = 'changed' where id = 1").update().await?;

        let reads = selects();
        let rows = comments.get().await?;

        assert!(matches!(rows[0].commentable.as_ref(), Some(Commentable::Post(post)) if post.title == "one"));
        assert!(matches!(rows[2].commentable.as_ref(), Some(Commentable::Article(article)) if article.title == "fresh"));
        assert_eq!(reads.load(Ordering::SeqCst), 1);

        let authors = Author::query().order_by(Author::id).cache_for(60)
            .with_cached_using(Author::posts, |query| query.query(|builder| builder.order_by(Post::id)));

        let rows = authors.get().await?;

        assert_eq!(rows[0].posts.len(), 2);

        let warm = reads.load(Ordering::SeqCst);

        assert_eq!(authors.get().await?[1].posts.len(), 1);
        assert_eq!(reads.load(Ordering::SeqCst), warm);

        let mut first = Post::query().filter(Post::id.eq(1)).first_or_fail().await?;

        update!(first { title: "observed" }).await?;
        assert_eq!(authors.get().await?[0].posts[0].title, "observed");

        Ok(())
    }).await
}

#[tokio::test]
async fn cold_fills_are_coalesced_and_generation_changes_stay_isolated() -> laravel::Result<()> {
    app()
        .scope(async || {
            let options = CacheOptions::default()
                .cache_for(60)
                .cache_tags(["fill"])
                .cache_lock(CacheLockOptions::default());

            let calls = AtomicUsize::new(0);

            let load = || async {
                calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(80)).await;

                Ok(17_u64)
            };

            let (first, second) = tokio::join!(
                options.remember("expensive", load),
                options.remember("expensive", load)
            );

            assert_eq!((first?, second?), (17, 17));
            assert_eq!(calls.load(Ordering::SeqCst), 1);

            let value = options
                .remember("in-flight", || async {
                    options.flush_query_cache(&["fill"]).await?;

                    Ok(42_u64)
                })
                .await?;

            assert_eq!(value, 42);

            assert_eq!(
                options
                    .remember("in-flight", || async { Ok(99_u64) })
                    .await?,
                99
            );

            let expired = options
                .clone()
                .cache_for(SystemTime::now() - Duration::from_secs(1));

            assert_eq!(
                expired
                    .remember("in-flight", || async { Ok(15_u64) })
                    .await?,
                15
            );

            assert_eq!(
                options
                    .remember("in-flight", || async { Ok(1_u64) })
                    .await?,
                99
            );

            Ok(())
        })
        .await
}

#[tokio::test]
async fn pivot_write_invalidation_preserves_commit_boundaries() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;

            let author = Author::query().find_or_fail(1).await?;

            let options = CacheOptions::default()
                .cache_for(60)
                .cache_tags(["author:1:roles"]);

            let roles = Author::roles.cached_for(&author, options.clone());

            assert_eq!(roles.count().await?, 1);

            let rollback: laravel::Result<()> = db::transaction(async |_| {
                Author::roles
                    .invalidate_after(
                        options.clone(),
                        vec!["author:1:roles".into()],
                        author.roles().attach(2),
                    )
                    .await?;

                assert_eq!(roles.count().await?, 2);

                Err(Error::msg("roll back"))
            })
            .await;

            assert!(rollback.is_err());
            assert_eq!(roles.count().await?, 1);

            Author::roles
                .invalidate_after(
                    options.clone(),
                    vec!["author:1:roles".into()],
                    author.roles().attach(2),
                )
                .await?;

            assert_eq!(roles.count().await?, 2);

            Author::roles
                .invalidate_after(
                    options,
                    vec!["author:1:roles".into()],
                    author.roles().detach(1),
                )
                .await?;

            assert_eq!(roles.get().await?[0].label, "viewer");

            Ok(())
        })
        .await
}

#[tokio::test]
async fn polymorphic_pivot_writes_refresh_related_queries() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;

            let post = Post::query().find_or_fail(1).await?;
            let tag = Tag::query().find_or_fail(2).await?;

            let options = CacheOptions::default()
                .cache_for(60)
                .cache_tags(["post:1:tags"]);

            let tags = vec!["post:1:tags".into()];

            let pinned = Post::tags
                .cached_for(&post, options.clone())
                .query(|query| query.filter(Tagging::pinned.eq(true)));

            assert_eq!(pinned.count().await?, 0);

            Post::tags
                .invalidate_after(
                    options.clone(),
                    tags.clone(),
                    post.tags()
                        .attach((&tag, joined!(Tagging { pinned: true }))),
                )
                .await?;

            assert_eq!(pinned.get().await?[0].label, "laravel");

            let reads = selects();

            for _ in 0..2 {
                let rows = post
                    .tags()
                    .get_cached_joined(options.clone(), |query| {
                        query.filter(Tagging::pinned.eq(true))
                    })
                    .await?;

                assert_eq!(rows[0].label, "laravel");
                assert!(rows[0].join.pinned);
            }

            assert_eq!(reads.load(Ordering::SeqCst), 1);

            Post::tags
                .invalidate_after(
                    options.clone(),
                    tags,
                    post.tags()
                        .update_join_row(&tag, joined!(Tagging { pinned: false })),
                )
                .await?;

            assert!(pinned.get().await?.is_empty());

            assert!(
                post.tags()
                    .get_cached_joined(options, |query| { query.filter(Tagging::pinned.eq(true)) })
                    .await?
                    .is_empty()
            );

            let with_tags = Post::query()
                .filter(Post::id.eq(1))
                .cache_for(60)
                .with_cached_using(Post::tags, |query| {
                    query.query(|query| query.order_by(Tag::id))
                });

            for _ in 0..2 {
                let post = with_tags.first_or_fail().await?;

                assert_eq!(post.tags.len(), 2);
                assert!(!post.tags[1].join.pinned);
            }

            Ok(())
        })
        .await
}

#[tokio::test]
async fn lock_timeout_and_producer_errors_do_not_change_cached_values() -> laravel::Result<()> {
    app()
        .scope(async || {
            let options = CacheOptions::default()
                .cache_for(60)
                .cache_lock(CacheLockOptions::default());

            let failed = options
                .remember::<u64, _, _>("retry", || async { Err(Error::msg("producer failed")) })
                .await;

            assert!(failed.unwrap_err().to_string().contains("producer failed"));

            let retry = options.clone().cache_lock(CacheLockOptions {
                lease: Duration::from_secs(1),
                wait: Duration::ZERO,
            });

            assert_eq!(retry.remember("retry", || async { Ok(7_u64) }).await?, 7);

            let invalid = retry.clone().cache_lock(CacheLockOptions {
                lease: Duration::ZERO,
                wait: Duration::ZERO,
            });

            assert_eq!(invalid.remember("retry", || async { Ok(9_u64) }).await?, 7);

            let bad_lease = invalid
                .remember("different key", || async { Ok(9_u64) })
                .await;

            assert!(
                bad_lease
                    .unwrap_err()
                    .to_string()
                    .contains("lease must be positive")
            );

            let (ready, locked) = tokio::sync::oneshot::channel();
            let (release, wait) = tokio::sync::oneshot::channel();

            let first = options.remember("overlap", || async {
                ready.send(()).unwrap();
                wait.await.unwrap();

                Ok(11_u64)
            });

            let second = async {
                locked.await.unwrap();

                let result = retry.remember("overlap", || async { Ok(13_u64) }).await;

                release.send(()).unwrap();

                result
            };

            let (first, second) = tokio::join!(first, second);

            assert_eq!(first?, 11);
            assert!(second.is_err());

            assert_eq!(
                retry.remember("overlap", || async { Ok(13_u64) }).await?,
                11
            );

            Ok(())
        })
        .await
}
