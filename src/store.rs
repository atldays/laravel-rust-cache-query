use std::future::Future;
use std::time::Instant;

use laravel::cache::Repository;
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use crate::CacheOptions;
use crate::key::CACHE_KEY_NAMESPACE;
use crate::laravel_compat::in_transaction;
use crate::options::{is_failover, verify_lock_store};
use crate::tags;

impl CacheOptions {
    /// Cache a typed result under an application-defined identity, with the same tags, TTL and
    /// optional stampede protection as a query. Include any data the result depends on.
    pub async fn remember<T, F, Fut>(&self, identity: &str, run: F) -> laravel::Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = laravel::Result<T>>,
    {
        if !self.enabled() || in_transaction().await {
            return run().await;
        }

        self.remember_read(identity, run).await
    }

    pub(crate) async fn remember_read<T, F, Fut>(
        &self,
        identity: &str,
        run: F,
    ) -> laravel::Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = laravel::Result<T>>,
    {
        let repository = self.repository()?;
        let tags = self.effective_tags();

        if !tags.is_empty() && is_failover(&repository) {
            return run().await;
        }

        let Some(lock_options) = self.lock else {
            let key = self.storage_key::<T>(&repository, identity, &tags).await?;

            return self.fill(&repository, &key, run).await;
        };

        let started = Instant::now();
        let mut producer = Some(run);

        loop {
            let key = self.storage_key::<T>(&repository, identity, &tags).await?;

            if let Some(result) = repository.get::<T>(&key).await? {
                return Ok(result);
            }

            verify_lock_store(&repository)?;

            if lock_options.lease.is_zero() {
                return Err(laravel::Error::msg("cache lock lease must be positive"));
            }

            let hash = hex::encode(Sha256::digest(key.as_bytes()));
            let lock_key = format!("{CACHE_KEY_NAMESPACE}:fill:{hash}");

            let lock = repository.lock(&lock_key, lock_options.lease);
            let remaining = lock_options.wait.saturating_sub(started.elapsed());

            if let Some(result) = lock
                .block(remaining)
                .get(|| async {
                    // A flush can rotate a generation while this producer is waiting.
                    if self.storage_key::<T>(&repository, identity, &tags).await? != key {
                        return Ok(None);
                    }

                    let producer = producer.take().expect("a producer runs at most once");

                    self.fill(&repository, &key, producer).await.map(Some)
                })
                .await?
            {
                return Ok(result);
            }

            if started.elapsed() >= lock_options.wait {
                return Err(laravel::Error::msg(
                    "query cache namespace changed while waiting for its lock",
                ));
            }
        }
    }

    async fn fill<T, F, Fut>(
        &self,
        repository: &Repository,
        key: &str,
        run: F,
    ) -> laravel::Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = laravel::Result<T>>,
    {
        if !self.enabled() {
            return run().await;
        }

        if let Some(result) = repository.get::<T>(key).await? {
            return Ok(result);
        }

        let value = run().await?;

        if let Some(ttl) = self.ttl() {
            repository.put(key, &value, ttl).await?;
        }

        Ok(value)
    }

    async fn storage_key<T>(
        &self,
        repository: &Repository,
        identity: &str,
        names: &[&str],
    ) -> laravel::Result<String> {
        let generations = tags::generations(repository, self, names).await?;

        let components = (
            &self.prefix,
            &self.scope,
            std::any::type_name::<T>(),
            generations,
            identity,
        );

        let data = serde_json::to_string(&components)
            .map_err(|error| laravel::Error::msg(error.to_string()))?;

        let hash = hex::encode(Sha256::digest(data.as_bytes()));

        Ok(if self.plain_key {
            format!("{CACHE_KEY_NAMESPACE}:{hash}:{data}")
        } else {
            format!("{CACHE_KEY_NAMESPACE}:{hash}")
        })
    }
}
