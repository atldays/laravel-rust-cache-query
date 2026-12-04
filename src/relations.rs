use std::any::TypeId;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use laravel::db::Builder;
use laravel::model::{
    ForeignKey, JoinRow, Joined, ManyToMany, Model, ModelList, Morph, MorphRelation, Relation,
};
use laravel_database::model::{MorphField, MorphQuery, MorphSlot, MorphType, Variant};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{CacheOptions, CachedQuery, QueryCacheable, flush_after_commit};

/// Attach and invalidate query caches around Laravel relation writes.
pub trait RelationCacheExt<P: Model>: Relation<P> {
    /// Read the related models through the cache using this parent's native relation query.
    fn cached_for(self, parent: &P, options: CacheOptions) -> CachedQuery<Self::Related>
    where
        Self::Related: QueryCacheable,
    {
        CachedQuery::new(
            self.__relation().query(parent),
            options.append_cache_tags(Self::Related::query_cache_options().base_tags),
        )
    }

    /// Run attach, detach, sync or a pivot update, then flush the affected tags after commit.
    fn invalidate_after<T, F: Future<Output = laravel::Result<T>>>(
        self,
        options: CacheOptions,
        tags: Vec<String>,
        write: F,
    ) -> impl Future<Output = laravel::Result<T>> {
        async move {
            let result = write.await?;

            flush_after_commit(options, tags).await?;

            Ok(result)
        }
    }
}

impl<P: Model, R: Relation<P>> RelationCacheExt<P> for R {}

/// Cache a many-to-many read that includes the native typed join rows.
pub trait JoinCacheExt<N: QueryCacheable, J: JoinRow>: Sized {
    fn get_cached_joined(
        self,
        options: CacheOptions,
        clauses: impl FnOnce(Builder<N>) -> Builder<N> + Send,
    ) -> impl Future<Output = laravel::Result<Vec<Joined<N, J>>>> + Send;
}

impl<P, N, J> JoinCacheExt<N, J> for ManyToMany<P, N, J>
where
    P: Model,
    N: QueryCacheable,
    J: JoinRow + Serialize + DeserializeOwned,
{
    async fn get_cached_joined(
        self,
        options: CacheOptions,
        clauses: impl FnOnce(Builder<N>) -> Builder<N> + Send,
    ) -> laravel::Result<Vec<Joined<N, J>>> {
        let options = options.append_cache_tags(N::query_cache_options().base_tags);
        let cached = CachedQuery::new(clauses(self.clone().query()), options);
        let joined = self.joined().query(|_| cached.query.clone());

        let (mut rows, connection) = cached
            .read("joined", (), || async {
                let rows = joined.get().await?;

                let connection = rows
                    .first()
                    .and_then(|row| row.model.__connection().name())
                    .map(str::to_owned);

                Ok((rows, connection))
            })
            .await?;

        if let Some(connection) = connection {
            let name = Arc::<str>::from(connection);

            for row in &mut rows {
                row.model.__read_from(&name);
            }
        }

        Ok(rows)
    }
}

impl<P: QueryCacheable> CachedQuery<P> {
    /// Load and cache the given relation using the root query's cache options.
    /// Eager reads of typed join rows use the native loader to retain their pivot data.
    pub fn with_cached<R>(self, relation: R) -> Self
    where
        R: Relation<P>,
        R::Related: QueryCacheable,
    {
        self.with_cached_using(relation, std::convert::identity)
    }

    /// Customize the relation query or override its inherited cache options.
    /// Eager reads of typed join rows use the native loader to retain their pivot data.
    pub fn with_cached_using<R, F>(mut self, relation: R, configure: F) -> Self
    where
        R: Relation<P>,
        R::Related: QueryCacheable,
        F: Fn(CachedQuery<R::Related>) -> CachedQuery<R::Related> + Send + Sync + 'static,
    {
        let configure = Arc::new(configure);

        self.loaders.push(Arc::new(move |parents, inherited| {
            let configure = Arc::clone(&configure);

            Box::pin(async move {
                let definition = relation.__relation();

                if definition
                    .join_table()
                    .is_some_and(|join| !join.columns.is_empty())
                {
                    let query = configure(CachedQuery::new(
                        laravel::model::__query::<R::Related>(),
                        inherited.clone(),
                    ));

                    return parents.load(relation.query(|_| query.query)).await;
                }

                for parent in parents {
                    let query = configure(relation.cached_for(parent, inherited.clone()));
                    let rows = query.get().await?;

                    definition.put(parent, rows)?;
                }

                Ok(())
            })
        }));

        self
    }

    /// Load polymorphic targets independently of the root cache.
    pub fn with_cached_morph<K: MorphField<Parent = P>>(mut self, morph: CachedMorph<K>) -> Self {
        self.loaders.push(Arc::new(move |parents, _| {
            let morph = morph.clone();

            Box::pin(async move { morph.load(parents).await })
        }));

        self
    }
}

/// Create an explicit loader for a Laravel Rust polymorphic relation.
pub trait MorphCacheExt<P: Model>: MorphRelation<P> {
    fn cached_morph(self, options: CacheOptions) -> CachedMorph<Self::Field> {
        CachedMorph {
            options,
            variants: Vec::new(),
        }
    }
}

impl<P: Model, R: MorphRelation<P>> MorphCacheExt<P> for R {}

type VariantLoader<K> = Arc<
    dyn for<'a> Fn(
            &'a mut [<K as MorphField>::Parent],
            CacheOptions,
        ) -> BoxFuture<'a, laravel::Result<()>>
        + Send
        + Sync,
>;

/// A polymorphic relation with a shared cache policy and overrides by target model.
pub struct CachedMorph<K: MorphField> {
    options: CacheOptions,
    variants: Vec<(TypeId, &'static str, VariantLoader<K>)>,
}

impl<K: MorphField> Clone for CachedMorph<K> {
    fn clone(&self) -> Self {
        Self {
            options: self.options.clone(),
            variants: self.variants.clone(),
        }
    }
}

impl<K: MorphField> CachedMorph<K> {
    /// Include a target type in the cached batch. Its callback runs after inheriting the
    /// relation's cache options and can choose to bypass or choose a different store.
    pub fn for_type<N, F>(mut self, configure: F) -> Self
    where
        N: QueryCacheable<Key = <K::Enum as Morph>::Key>,
        K::Enum: Variant<N>,
        F: Fn(CachedQuery<N>) -> CachedQuery<N> + Send + Sync + 'static,
    {
        let model = TypeId::of::<N>();

        self.variants
            .retain(|(registered, _, _)| *registered != model);

        let configure = Arc::new(configure);

        self.variants.push((
            model,
            N::META.morph,
            Arc::new(move |parents, options| {
                let configure = Arc::clone(&configure);

                Box::pin(
                    async move { load_variant::<K, N, _>(parents, options, &*configure).await },
                )
            }),
        ));

        self
    }

    /// Load one parent through the same policies used for batch loading.
    pub async fn first(&self, parent: &K::Parent) -> laravel::Result<Option<K::Enum>> {
        let mut parent = parent.clone();

        let Some((morph, _)) = target::<K>(&parent) else {
            return Ok(None);
        };

        if self
            .variants
            .iter()
            .all(|(_, name, _)| *name != morph.name())
        {
            return MorphQuery::<K>::__new(&parent).first().await;
        }

        self.load(std::slice::from_mut(&mut parent)).await?;

        Ok(K::field(&mut parent).loaded_mut().cloned())
    }

    /// Group by target type and connection. Types without a registered policy stay native.
    pub async fn load(&self, parents: &mut [K::Parent]) -> laravel::Result<()> {
        for (_, _, load) in &self.variants {
            load(parents, self.options.clone()).await?;
        }

        for parent in parents {
            let handled = target::<K>(parent).is_some_and(|(morph, _)| {
                self.variants
                    .iter()
                    .any(|(_, name, _)| *name == morph.name())
            });

            if !handled {
                let found = MorphQuery::<K>::__new(parent).first().await?;

                K::field(parent).fill(found, K::NAME)?;
            }
        }

        Ok(())
    }
}

type Target<K> = (
    MorphType<<K as MorphField>::Enum>,
    <<K as MorphField>::Enum as Morph>::Key,
);

fn target<K: MorphField>(parent: &K::Parent) -> Option<Target<K>> {
    let kind = *K::TYPE.get(parent).key()?;
    let key = K::ID.get(parent).key()?.clone();

    Some((kind, key))
}

async fn load_variant<K, N, F>(
    parents: &mut [K::Parent],
    options: CacheOptions,
    configure: &F,
) -> laravel::Result<()>
where
    K: MorphField,
    N: QueryCacheable<Key = <K::Enum as Morph>::Key>,
    K::Enum: Variant<N>,
    F: Fn(CachedQuery<N>) -> CachedQuery<N>,
{
    let mut groups = BTreeMap::<Option<String>, Vec<(usize, N::Key)>>::new();

    for (index, parent) in parents.iter().enumerate() {
        if let Some((kind, key)) = target::<K>(parent)
            && kind.is::<N>()
        {
            let connection = parent.__connection().name().map(str::to_owned);

            groups.entry(connection).or_default().push((index, key));
        }
    }

    let options = options.append_cache_tags(N::query_cache_options().base_tags);

    for (connection, targets) in groups {
        let mut seen = HashSet::new();

        let keys = targets
            .iter()
            .map(|(_, key)| key.clone())
            .filter(|key| seen.insert(key.clone()))
            .collect::<Vec<_>>();

        let mut query = laravel::model::__query::<N>().filter(N::META.key.expr().is_in(keys));

        if N::META.connection.is_none()
            && let Some(connection) = connection
        {
            query = query.connection(connection);
        }

        let rows = configure(CachedQuery::new(query, options.clone()))
            .get()
            .await?;

        let keyed = rows
            .into_iter()
            .map(|row| (N::META.key.get(&row).clone(), row))
            .collect::<HashMap<_, _>>();

        for (index, key) in targets {
            let found = keyed.get(&key).cloned().map(K::Enum::from);

            K::field(&mut parents[index]).fill(found, K::NAME)?;
        }
    }

    Ok(())
}
