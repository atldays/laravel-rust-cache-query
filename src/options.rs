use std::time::{Duration, SystemTime};

use laravel::cache::{self, Repository};
use laravel::config::cache::StoreConfig;

use crate::key::CACHE_KEY_NAMESPACE;
use crate::tags;

/// Expiration of a stored result.
#[derive(Clone, Copy, Debug)]
pub enum CacheLifetime {
    For(Duration),
    Until(SystemTime),
    Forever,
}

impl From<u64> for CacheLifetime {
    fn from(seconds: u64) -> Self {
        Self::For(Duration::from_secs(seconds))
    }
}

impl From<Duration> for CacheLifetime {
    fn from(duration: Duration) -> Self {
        Self::For(duration)
    }
}

impl From<SystemTime> for CacheLifetime {
    fn from(time: SystemTime) -> Self {
        Self::Until(time)
    }
}

/// The lease and the maximum wait for another cache producer.
#[derive(Clone, Copy, Debug)]
pub struct CacheLockOptions {
    pub lease: Duration,
    pub wait: Duration,
}

impl Default for CacheLockOptions {
    fn default() -> Self {
        Self {
            lease: Duration::from_secs(30),
            wait: Duration::from_secs(5),
        }
    }
}

/// Options that can be shared by model, table, relation and callback caches.
#[derive(Clone, Debug)]
pub struct CacheOptions {
    lifetime: Option<CacheLifetime>,
    store: Option<String>,
    repository: Option<Repository>,
    pub(crate) tags: Vec<String>,
    pub(crate) base_tags: Vec<String>,
    pub(crate) prefix: String,
    pub(crate) scope: String,
    pub(crate) plain_key: bool,
    pub(crate) lock: Option<CacheLockOptions>,
    forever: Duration,
}

impl Default for CacheOptions {
    fn default() -> Self {
        Self {
            lifetime: None,
            store: None,
            repository: None,
            tags: Vec::new(),
            base_tags: Vec::new(),
            prefix: CACHE_KEY_NAMESPACE.into(),
            scope: String::new(),
            plain_key: false,
            lock: None,
            forever: Duration::from_secs(10 * 365 * 24 * 60 * 60),
        }
    }
}

impl CacheOptions {
    pub fn cache_for(mut self, lifetime: impl Into<CacheLifetime>) -> Self {
        self.lifetime = Some(lifetime.into());

        self
    }

    /// Use the configured long-lived TTL on Laravel stores, which require a finite TTL.
    pub fn cache_forever(self) -> Self {
        self.cache_for(CacheLifetime::Forever)
    }

    pub fn forever_ttl(mut self, ttl: Duration) -> Self {
        self.forever = ttl;

        self
    }

    pub fn dont_cache(mut self) -> Self {
        self.lifetime = None;

        self
    }

    pub fn cache_store(mut self, store: impl Into<String>) -> Self {
        self.store = Some(store.into());
        self.repository = None;

        self
    }

    pub fn cache_repository(mut self, repository: Repository) -> Self {
        self.repository = Some(repository);

        self
    }

    pub fn cache_tags(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.tags = tags.into_iter().map(Into::into).collect();

        self
    }

    pub fn append_cache_tags(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.tags.extend(tags.into_iter().map(Into::into));

        self
    }

    pub fn cache_base_tags(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.base_tags = tags.into_iter().map(Into::into).collect();

        self
    }

    pub fn cache_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = prefix.into();

        self
    }

    /// Put result keys and tag generations in the same application-defined scope.
    pub fn cache_scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = scope.into();

        self
    }

    /// Include SQL and its parameters in the visible cache key.
    pub fn with_plain_key(mut self, enabled: bool) -> Self {
        self.plain_key = enabled;

        self
    }

    pub fn cache_lock(mut self, options: CacheLockOptions) -> Self {
        self.lock = Some(options);

        self
    }

    pub fn without_cache_lock(mut self) -> Self {
        self.lock = None;

        self
    }

    pub(crate) fn repository(&self) -> laravel::Result<Repository> {
        if let Some(repository) = &self.repository {
            return Ok(repository.clone());
        }

        match &self.store {
            Some(name) => cache::store(name),
            None => cache::manager().default_store(),
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.ttl().is_some()
    }

    pub(crate) fn ttl(&self) -> Option<Duration> {
        let duration = match self.lifetime? {
            CacheLifetime::For(duration) => duration,
            CacheLifetime::Until(time) => time.duration_since(SystemTime::now()).ok()?,
            CacheLifetime::Forever => self.forever,
        };

        (!duration.is_zero()).then_some(duration)
    }

    pub(crate) fn effective_tags(&self) -> Vec<&str> {
        let mut tags = self
            .base_tags
            .iter()
            .chain(&self.tags)
            .map(String::as_str)
            .collect::<Vec<_>>();

        tags.sort_unstable();
        tags.dedup();

        tags
    }

    /// Invalidate the supplied tags in the same scope and store as the query. An empty slice
    /// invalidates the base tags.
    pub async fn flush_query_cache(&self, tags: &[&str]) -> laravel::Result<()> {
        let repository = self.repository()?;

        let tags = if tags.is_empty() {
            self.base_tags.iter().map(String::as_str).collect()
        } else {
            tags.to_vec()
        };

        tags::flush(&repository, self, &tags).await
    }
}

pub(crate) fn is_failover(repository: &Repository) -> bool {
    matches!(
        laravel::config().cache.stores.get(repository.name()),
        Some(StoreConfig::Failover(_))
    )
}

pub(crate) fn verify_lock_store(repository: &Repository) -> laravel::Result<()> {
    if matches!(
        laravel::config().cache.stores.get(repository.name()),
        Some(StoreConfig::Discard | StoreConfig::Failover(_))
    ) {
        return Err(laravel::Error::msg(
            "query cache needs a store with an atomic lock",
        ));
    }

    Ok(())
}
