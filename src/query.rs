use std::borrow::Borrow;
use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use laravel::cache::Repository;
use laravel::db::{self, Builder, Decode, FromRow, IntoColumn, IntoExpr};
use laravel::model::{
    Column, ComparableTo, IntoEager, Model, ModelList, ModelNotFound, QueryTable,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{CacheLifetime, CacheLockOptions, CacheOptions, key, laravel_compat};

/// A model whose cached representation can be round-tripped through Serde.
pub trait QueryCacheable: Model + Serialize + DeserializeOwned {
    /// Settings used by `cached()` and inherited by explicit query overrides.
    fn query_cache_options() -> CacheOptions {
        CacheOptions::default().cache_base_tags([std::any::type_name::<Self>()])
    }

    /// Tags to invalidate when this model is written.
    fn query_cache_tags_to_invalidate(&self) -> Vec<String> {
        Self::query_cache_options().base_tags
    }
}

/// Attaches caching to the existing Laravel builder.
pub trait CacheQuery<M>: Sized {
    fn cached(self) -> CachedQuery<M>;

    fn cache_for(self, lifetime: impl Into<CacheLifetime>) -> CachedQuery<M> {
        self.cached().cache_for(lifetime)
    }

    fn cache_forever(self) -> CachedQuery<M> {
        self.cached().cache_forever()
    }
}

impl<M: QueryCacheable> CacheQuery<M> for Builder<M> {
    fn cached(self) -> CachedQuery<M> {
        CachedQuery::new(self, M::query_cache_options())
    }
}

impl CacheQuery<()> for Builder<()> {
    fn cached(self) -> CachedQuery<()> {
        CachedQuery::new(self, CacheOptions::default())
    }
}

type Loader<M> = Arc<
    dyn for<'a> Fn(&'a mut Vec<M>, &'a CacheOptions) -> BoxFuture<'a, laravel::Result<()>>
        + Send
        + Sync,
>;

/// A Laravel builder with per-query cache options.
#[must_use = "a query does nothing until it is executed"]
pub struct CachedQuery<M = ()> {
    pub(crate) query: Builder<M>,
    pub(crate) options: CacheOptions,
    pub(crate) loaders: Vec<Loader<M>>,
}

impl<M> Clone for CachedQuery<M> {
    fn clone(&self) -> Self {
        Self {
            query: self.query.clone(),
            options: self.options.clone(),
            loaders: self.loaders.clone(),
        }
    }
}

impl<M> CachedQuery<M> {
    pub(crate) fn new(query: Builder<M>, options: CacheOptions) -> Self {
        Self {
            query,
            options,
            loaders: Vec::new(),
        }
    }

    /// Add native clauses before cache eligibility and keys are evaluated.
    pub fn query(mut self, clauses: impl FnOnce(Builder<M>) -> Builder<M>) -> Self {
        self.query = clauses(self.query);

        self
    }

    /// Configure this query's cache, starting from its current options.
    pub fn configure_cache(mut self, configure: impl FnOnce(CacheOptions) -> CacheOptions) -> Self {
        self.options = configure(self.options);

        self
    }

    pub fn into_inner(self) -> Builder<M> {
        self.query
    }

    pub fn cache_for(self, lifetime: impl Into<CacheLifetime>) -> Self {
        self.configure_cache(|options| options.cache_for(lifetime))
    }

    pub fn cache_forever(self) -> Self {
        self.configure_cache(CacheOptions::cache_forever)
    }

    pub fn dont_cache(self) -> Self {
        self.configure_cache(CacheOptions::dont_cache)
    }

    pub fn cache_store(self, store: impl Into<String>) -> Self {
        self.configure_cache(|options| options.cache_store(store))
    }

    pub fn cache_repository(self, repository: Repository) -> Self {
        self.configure_cache(|options| options.cache_repository(repository))
    }

    pub fn cache_base_tags(self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.configure_cache(|options| options.cache_base_tags(tags))
    }

    pub fn cache_tags(self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.configure_cache(|options| options.cache_tags(tags))
    }

    pub fn append_cache_tags(self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.configure_cache(|options| options.append_cache_tags(tags))
    }

    pub fn cache_prefix(self, prefix: impl Into<String>) -> Self {
        self.configure_cache(|options| options.cache_prefix(prefix))
    }

    pub fn cache_scope(self, scope: impl Into<String>) -> Self {
        self.configure_cache(|options| options.cache_scope(scope))
    }

    pub fn with_plain_key(self, enabled: bool) -> Self {
        self.configure_cache(|options| options.with_plain_key(enabled))
    }

    pub fn cache_lock(self, options: CacheLockOptions) -> Self {
        self.configure_cache(|cache| cache.cache_lock(options))
    }

    pub fn without_cache_lock(self) -> Self {
        self.configure_cache(CacheOptions::without_cache_lock)
    }

    pub async fn flush_query_cache(&self) -> laravel::Result<()> {
        self.options
            .flush_query_cache(&self.options.effective_tags())
            .await
    }

    pub(crate) async fn read<T, F, Fut>(
        &self,
        operation: &str,
        extra: impl Serialize,
        run: F,
    ) -> laravel::Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = laravel::Result<T>>,
    {
        if !self.options.enabled() {
            return run().await;
        }

        let Some(connection) = laravel_compat::read_connection(&self.query).await? else {
            return run().await;
        };

        let Some(identity) = key::for_query::<M, T>(&self.query, &connection, operation, extra)
        else {
            return run().await;
        };

        self.options.remember_read(&identity, run).await
    }

    pub async fn count(&self) -> laravel::Result<u64> {
        self.read("count", (), || self.query.count()).await
    }

    pub async fn exists(&self) -> laravel::Result<bool> {
        self.read("exists", (), || self.query.exists()).await
    }

    pub async fn doesnt_exist(&self) -> laravel::Result<bool> {
        Ok(!self.exists().await?)
    }

    pub async fn min<T: Decode + Serialize + DeserializeOwned + Send + 'static>(
        &self,
        column: impl IntoColumn,
    ) -> laravel::Result<Option<T>> {
        let expr = column.into_column();

        self.read("min", format!("{expr:?}"), || self.query.min(expr))
            .await
    }

    pub async fn max<T: Decode + Serialize + DeserializeOwned + Send + 'static>(
        &self,
        column: impl IntoColumn,
    ) -> laravel::Result<Option<T>> {
        let expr = column.into_column();

        self.read("max", format!("{expr:?}"), || self.query.max(expr))
            .await
    }

    pub async fn sum<T: Decode + Serialize + DeserializeOwned + Send + 'static>(
        &self,
        column: impl IntoColumn,
    ) -> laravel::Result<Option<T>> {
        let expr = column.into_column();

        self.read("sum", format!("{expr:?}"), || self.query.sum(expr))
            .await
    }

    pub async fn avg(&self, column: impl IntoColumn) -> laravel::Result<Option<f64>> {
        let expr = column.into_column();

        Ok(self
            .read("avg", format!("{expr:?}"), || async {
                Ok(self.query.avg(expr).await?.map(f64::to_bits))
            })
            .await?
            .map(f64::from_bits))
    }
}

impl CachedQuery<()> {
    /// Add a scalar subquery and inherit its tags in the outer query's cache store and scope.
    pub fn select_sub<N>(self, subquery: CachedQuery<N>, alias: impl Into<String>) -> Self {
        self.append_cache_tags(subquery.options.effective_tags())
            .query(|query| query.add_select([subquery.query.alias(alias)]))
    }

    pub async fn get<T: FromRow + Serialize + DeserializeOwned>(&self) -> laravel::Result<Vec<T>> {
        self.read("get", (), || self.query.get::<T>()).await
    }

    pub async fn first<T: FromRow + Serialize + DeserializeOwned>(
        &self,
    ) -> laravel::Result<Option<T>> {
        Ok(self
            .read("first", (), || async {
                Ok(CachedOption::from(self.query.first::<T>().await?))
            })
            .await?
            .into_option())
    }

    pub async fn find<T: FromRow + Serialize + DeserializeOwned>(
        &self,
        id: impl IntoExpr,
    ) -> laravel::Result<Option<T>> {
        self.clone()
            .query(|query| query.filter(db::col("id").eq(id)))
            .first()
            .await
    }

    pub async fn first_or_fail<T: FromRow + Serialize + DeserializeOwned>(
        &self,
    ) -> laravel::Result<T> {
        self.first().await?.ok_or_else(|| db::RecordNotFound.into())
    }

    pub async fn sole<T: FromRow + Serialize + DeserializeOwned>(&self) -> laravel::Result<T> {
        let mut rows = self
            .clone()
            .query(|query| query.limit(2))
            .get::<T>()
            .await?;

        match (rows.pop(), rows.is_empty()) {
            (Some(row), true) => Ok(row),
            (None, _) => Err(db::RecordNotFound.into()),
            (Some(_), false) => Err(db::MultipleRecordsFound.into()),
        }
    }

    pub async fn pluck<T: Decode + Serialize + DeserializeOwned + Send + 'static>(
        &self,
        column: impl IntoColumn,
    ) -> laravel::Result<Vec<T>> {
        let expr = column.into_column();

        self.read("pluck", format!("{expr:?}"), || self.query.pluck(expr))
            .await
    }

    pub async fn value<T: Decode + Serialize + DeserializeOwned + Send + 'static>(
        &self,
        column: impl IntoColumn,
    ) -> laravel::Result<Option<T>> {
        let expr = column.into_column();

        Ok(self
            .read("value", format!("{expr:?}"), || async {
                Ok(CachedOption::from(self.query.value(expr).await?))
            })
            .await?
            .into_option())
    }

    /// Values in row order keyed by a second projection. The last row for a repeated key wins.
    pub async fn pluck_keyed<K, V>(
        &self,
        value: impl IntoColumn,
        key: impl IntoColumn,
    ) -> laravel::Result<Vec<(K, V)>>
    where
        K: Decode + Eq + Hash + Clone + Serialize + DeserializeOwned + Send + 'static,
        V: Decode + Serialize + DeserializeOwned + Send + 'static,
    {
        let query = self.clone().query(|query| {
            query.select((
                key.into_column().alias("__cache_key"),
                value.into_column().alias("__cache_value"),
            ))
        });

        let pairs = query.get::<Pair<K, V>>().await?;
        let mut entries: Vec<(K, V)> = Vec::new();
        let mut indices = HashMap::<K, usize>::new();

        for Pair { key, value } in pairs {
            match indices.get(&key) {
                Some(&index) => entries[index].1 = value,
                None => {
                    indices.insert(key.clone(), entries.len());
                    entries.push((key, value));
                }
            }
        }

        Ok(entries)
    }
}

#[derive(Serialize, Deserialize)]
struct Pair<K, V> {
    key: K,
    value: V,
}

impl<K: Decode, V: Decode> FromRow for Pair<K, V> {
    fn from_row(row: &db::AnyRow) -> laravel::Result<Self> {
        Ok(Self {
            key: row.try_get("__cache_key")?,
            value: row.try_get("__cache_value")?,
        })
    }
}

impl<M: QueryCacheable> CachedQuery<M> {
    /// Load relations natively after reading the cached root models.
    pub fn with<R: IntoEager<M> + Clone + Send + Sync + 'static>(mut self, relations: R) -> Self {
        self.loaders.push(Arc::new(move |models, _| {
            let relations = relations.clone();

            Box::pin(async move { models.load(relations).await })
        }));

        self
    }

    pub(crate) async fn load(&self, mut models: Vec<M>) -> laravel::Result<Vec<M>> {
        for load in &self.loaders {
            if !models.is_empty() {
                load(&mut models, &self.options).await?;
            }
        }

        Ok(models)
    }

    pub async fn get(&self) -> laravel::Result<Vec<M>> {
        let saved = self
            .read("get", (), || async {
                Ok(SavedModels::new(self.query.get().await?))
            })
            .await?;

        self.load(saved.restore()).await
    }

    pub async fn first(&self) -> laravel::Result<Option<M>> {
        let saved = self
            .read("first", (), || async {
                Ok(SavedModels::new(
                    self.query.first().await?.into_iter().collect(),
                ))
            })
            .await?;

        Ok(self.load(saved.restore()).await?.into_iter().next())
    }

    pub async fn first_or_fail(&self) -> laravel::Result<M> {
        self.first().await?.ok_or_else(|| {
            ModelNotFound {
                model: M::META.name,
                key: None,
            }
            .into()
        })
    }

    pub async fn find(&self, key: impl ComparableTo<M::Key>) -> laravel::Result<Option<M>> {
        self.clone()
            .query(|query| query.filter(M::META.key.eq(key)))
            .first()
            .await
    }

    pub async fn find_many<K: IntoIterator<Item: Borrow<M::Key> + IntoExpr>>(
        &self,
        keys: K,
    ) -> laravel::Result<Vec<M>> {
        let keys = keys
            .into_iter()
            .map(IntoExpr::into_expr)
            .collect::<Vec<_>>();

        self.clone()
            .query(|query| query.filter(M::META.key.expr().is_in(keys)))
            .get()
            .await
    }

    pub async fn sole(&self) -> laravel::Result<M> {
        let mut rows = self.clone().query(|query| query.limit(2)).get().await?;

        match (rows.pop(), rows.is_empty()) {
            (Some(model), true) => Ok(model),
            (None, _) => Err(db::RecordNotFound.into()),
            (Some(_), false) => Err(db::MultipleRecordsFound.into()),
        }
    }

    pub async fn pluck<
        C: QueryTable<M>,
        T: Decode + Serialize + DeserializeOwned + Send + 'static,
    >(
        &self,
        column: Column<C, T>,
    ) -> laravel::Result<Vec<T>> {
        self.read("pluck", format!("{:?}", column.expr()), || {
            self.query.pluck(column)
        })
        .await
    }

    pub async fn value<
        C: QueryTable<M>,
        T: Decode + Serialize + DeserializeOwned + Send + 'static,
    >(
        &self,
        column: Column<C, T>,
    ) -> laravel::Result<Option<T>> {
        Ok(self
            .read("value", format!("{:?}", column.expr()), || async {
                Ok(CachedOption::from(self.query.value(column).await?))
            })
            .await?
            .into_option())
    }

    pub async fn pluck_keyed<K, V>(
        &self,
        value: impl IntoColumn,
        key: impl IntoColumn,
    ) -> laravel::Result<Vec<(K, V)>>
    where
        K: Decode + Eq + Hash + Clone + Serialize + DeserializeOwned + Send + 'static,
        V: Decode + Serialize + DeserializeOwned + Send + 'static,
    {
        let query = self.query.clone().select_column(M::META.key.expr());

        CachedQuery::new(query, self.options.clone())
            .pluck_keyed(value, key)
            .await
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SavedModels<M> {
    rows: Vec<M>,
    connection: Option<String>,
}

impl<M: Model> SavedModels<M> {
    pub(crate) fn new(rows: Vec<M>) -> Self {
        let connection = rows
            .first()
            .and_then(|model| model.__connection().name())
            .map(str::to_owned);

        Self { rows, connection }
    }

    pub(crate) fn restore(mut self) -> Vec<M> {
        if let Some(connection) = self.connection {
            let name = Arc::<str>::from(connection);

            for model in &mut self.rows {
                model.__read_from(&name);
            }
        }

        self.rows
    }
}

/// Keep an absent row distinct from a row whose selected value is SQL NULL.
#[derive(Serialize, Deserialize)]
enum CachedOption<T> {
    Missing,
    Found(T),
}

impl<T> From<Option<T>> for CachedOption<T> {
    fn from(value: Option<T>) -> Self {
        match value {
            Some(value) => Self::Found(value),
            None => Self::Missing,
        }
    }
}

impl<T> CachedOption<T> {
    fn into_option(self) -> Option<T> {
        match self {
            Self::Found(value) => Some(value),
            Self::Missing => None,
        }
    }
}
