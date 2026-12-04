#![cfg(all(feature = "database-postgres", feature = "redis"))]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, col};
use laravel::numeric::Decimal;
use laravel_cache_query::{CacheLockOptions, CacheQuery};

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and Redis services"]
async fn redis_lock_coalesces_sql_and_postgres_locks_bypass_cache() -> laravel::Result<()> {
    let postgres = std::env::var("QC_PROBE_PG_URL").expect("set QC_PROBE_PG_URL");
    let redis = std::env::var("QC_PROBE_REDIS_URL").expect("set QC_PROBE_REDIS_URL");

    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([("REDIS_URL", redis.as_str()), ("CACHE_STORE", "redis")])
        .with_config(move |config, _| {
            config.database.default = "primary".into();

            config
                .database
                .add_connection("primary", ConnectionConfig::new(postgres.clone()));

            config
                .database
                .add_connection("locker", ConnectionConfig::new(postgres));
        })
        .create();

    app.scope(async || {
        // Separate repeated hook runs and concurrently checked commits.
        let table = format!("lrcq_probe_{}", uuid::Uuid::new_v4().simple());
        let connection = db::default_connection()?;

        connection
            .schema()
            .create(&table, |table| {
                table.big_integer("id").primary();
                table.decimal("amount", 30, 8);
                table.boolean("active");
            })
            .await?;

        let verified = verify_cache_behavior(&app, &table).await;
        let dropped = connection.schema().drop(table).await;

        verified?;

        dropped
    })
    .await
}

async fn verify_cache_behavior(app: &Application, table: &str) -> laravel::Result<()> {
    let exact = "12345678901234567890.12345678".parse::<Decimal>().unwrap();

    db::table(table).insert([
        db::values! { id: 1_i64, amount: exact.clone(), active: false },
        db::values! { id: 2_i64, amount: "0.00000001".parse::<Decimal>().unwrap(), active: true },
    ]).await?;

    let records = db::table(table)
        .order_by("id")
        .cache_for(60)
        .cache_tags([table]);

    let first = records.clone().query(|query| query.filter(col("id").eq(1)));

    for _ in 0..2 {
        let amount = first.value::<Decimal>("amount").await?.unwrap();

        assert_eq!(amount, exact);
        assert_eq!(first.sum::<Decimal>("amount").await?, Some(amount));
        assert_eq!(first.pluck::<bool>("active").await?, [false]);
    }

    let reads = Arc::new(AtomicUsize::new(0));
    let captured = reads.clone();

    db::listen(move |query| {
        if query.sql.contains("pg_sleep(") {
            captured.fetch_add(1, Ordering::SeqCst);
        }
    });

    let slow = db::table(table)
        .select(["id"])
        .order_by("id")
        .filter(db::raw!("(select 1 from pg_sleep(0.2)) = 1"))
        .cache_for(60)
        .cache_tags([table])
        .cache_lock(CacheLockOptions {
            lease: Duration::from_secs(10),
            wait: Duration::from_secs(5),
        });

    let (a, b) = tokio::join!(slow.get::<i64>(), slow.get::<i64>());

    assert_eq!((a?, b?), (vec![1, 2], vec![1, 2]));
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    slow.flush_query_cache().await?;
    assert_eq!(slow.get::<i64>().await?, [1, 2]);
    assert_eq!(reads.load(Ordering::SeqCst), 2);

    let locked = db::table(table)
        .select(["id"])
        .order_by("id")
        .skip_locked()
        .cache_for(60);

    assert_eq!(locked.get::<i64>().await?, [1, 2]);

    let holder_app = app.clone();
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();

    let locked_table = table.to_owned();

    let holder = tokio::spawn(async move {
        holder_app
            .scope(async || {
                db::connection("locker")?
                    .transaction(async |_| {
                        db::table(locked_table)
                            .connection("locker")
                            .filter(col("id").eq(1))
                            .lock_for_update()
                            .pluck::<i64>("id")
                            .await?;

                        ready_tx.send(()).expect("reader is waiting");
                        release_rx.await.expect("reader will release");

                        Ok(())
                    })
                    .await
            })
            .await
    });

    tokio::time::timeout(Duration::from_secs(5), ready_rx)
        .await
        .expect("lock acquired")
        .expect("locker alive");

    let filtered = locked.get::<i64>().await;

    release_tx.send(()).expect("locker still active");
    holder.await.expect("locker completes")?;
    assert_eq!(filtered?, [2]);

    let invalid_aggregate = db::table(table).lock_for_update().cache_for(60);

    let native = db::table(table)
        .lock_for_update()
        .sum::<Decimal>("amount")
        .await;

    let cached = invalid_aggregate.sum::<Decimal>("amount").await;

    assert_eq!(native.is_ok(), cached.is_ok());

    Ok(())
}
