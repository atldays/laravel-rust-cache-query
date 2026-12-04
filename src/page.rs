use std::sync::Arc;

use futures_util::TryStreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::{self, BoxStream};
use laravel::db::{Expr, FromRow, IntoExpr, col};
use laravel::pagination::{CursorPaginator, Paginate, Paginator, SimplePaginator};
use laravel_database::pagination::{paginate_with, simple_paginate_with};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::laravel_compat::{ChunkBounds, chunk_bounds};
use crate::query::SavedModels;
use crate::{CachedQuery, QueryCacheable};

/// Rows and opaque Laravel cursors, independent of the current URL.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CursorPage<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
    pub previous_cursor: Option<String>,
    pub per_page: u64,
}

fn cursor_page<T>(page: CursorPaginator<T>) -> CursorPage<T> {
    CursorPage {
        next_cursor: page.next_cursor(),
        previous_cursor: page.previous_cursor(),
        per_page: page.per_page(),
        items: page.into_items(),
    }
}

#[derive(Serialize, Deserialize)]
struct SavedCursor<M> {
    items: SavedModels<M>,
    next: Option<String>,
    previous: Option<String>,
    per_page: u64,
}

impl<M: QueryCacheable> CachedQuery<M> {
    /// Cache the total and the requested page independently.
    pub fn paginate(&self, per_page: u64) -> Paginate<Paginator<M>> {
        let cached = self.clone();

        paginate_with(per_page, move |offset, limit| {
            Box::pin(async move {
                // The native paginator removes any existing row bounds for its total.
                // An out-of-range page obtains that total without fetching any rows.
                let total = cached
                    .read("page_total", (), || async {
                        Ok(cached.query.paginate(1).page(u64::MAX).await?.total())
                    })
                    .await?;

                let items = if offset < total {
                    cached
                        .query(|query| query.offset(offset).limit(limit))
                        .get()
                        .await?
                } else {
                    Vec::new()
                };

                Ok((items, total))
            }) as BoxFuture<'static, laravel::Result<(Vec<M>, u64)>>
        })
    }

    /// Cache one page and the extra row used to detect another page.
    pub fn simple_paginate(&self, per_page: u64) -> Paginate<SimplePaginator<M>> {
        let cached = self.clone();

        simple_paginate_with(per_page, move |offset, limit| {
            Box::pin(async move {
                cached
                    .query(|query| query.offset(offset).limit(limit))
                    .get()
                    .await
            })
        })
    }

    /// Cache a page returned by Laravel's keyset paginator. Pass `None` for the first page.
    pub async fn cursor_paginate(
        &self,
        per_page: u64,
        cursor: Option<&str>,
    ) -> laravel::Result<CursorPage<M>> {
        let result = self
            .read("cursor_page", (per_page, cursor), || async {
                let page = cursor_page(
                    self.query
                        .cursor_paginate(per_page)
                        .cursor(cursor.unwrap_or(""))
                        .await?,
                );

                Ok(SavedCursor {
                    items: SavedModels::new(page.items),
                    next: page.next_cursor,
                    previous: page.previous_cursor,
                    per_page: page.per_page,
                })
            })
            .await?;

        Ok(CursorPage {
            items: self.load(result.items.restore()).await?,
            next_cursor: result.next,
            previous_cursor: result.previous,
            per_page: result.per_page,
        })
    }

    /// Open a native cursor. Its stream never enters the cache.
    pub fn cursor(&self) -> BoxStream<'static, laravel::Result<M>> {
        self.query.cursor()
    }

    /// Read ordered chunks, caching each chunk as a separate query.
    pub fn chunk(&self, size: u64) -> BoxStream<'static, laravel::Result<Vec<M>>> {
        match chunk_bounds(&self.query) {
            Some(bounds) if bounds.ordered && size > 0 => {
                let base = self.clone();

                offset_chunks(bounds, size, move |offset, limit| {
                    let page = base
                        .clone()
                        .query(|query| query.offset(offset).limit(limit));

                    async move { page.get().await }
                })
            }
            _ => self.query.chunk(size),
        }
    }

    /// Flatten the independently cached chunks of an ordered read.
    pub fn lazy(&self, size: u64) -> BoxStream<'static, laravel::Result<M>> {
        flatten(self.chunk(size))
    }

    /// Stream independently cached pages ordered by the model key.
    pub fn chunk_by_id(&self, size: u64) -> BoxStream<'static, laravel::Result<Vec<M>>> {
        self.chunk_by_key(size, false)
    }

    pub fn chunk_by_id_desc(&self, size: u64) -> BoxStream<'static, laravel::Result<Vec<M>>> {
        self.chunk_by_key(size, true)
    }

    pub fn lazy_by_id(&self, size: u64) -> BoxStream<'static, laravel::Result<M>> {
        flatten(self.chunk_by_id(size))
    }

    pub fn lazy_by_id_desc(&self, size: u64) -> BoxStream<'static, laravel::Result<M>> {
        flatten(self.chunk_by_id_desc(size))
    }

    fn chunk_by_key(
        &self,
        size: u64,
        descending: bool,
    ) -> BoxStream<'static, laravel::Result<Vec<M>>> {
        if let Some(bounds) = chunk_bounds(&self.query)
            && size > 0
        {
            return keyset_chunks(
                self.clone(),
                bounds,
                size,
                KeyOrder {
                    column: M::META.key.expr(),
                    descending,
                },
                |row| M::META.key.get(row).clone(),
                |page| async move { page.get().await },
            );
        }

        if descending {
            self.query.chunk_by_id_desc(size)
        } else {
            self.query.chunk_by_id(size)
        }
    }
}

impl CachedQuery<()> {
    pub fn paginate<T>(&self, per_page: u64) -> Paginate<Paginator<T>>
    where
        T: FromRow + Serialize + DeserializeOwned + Send + Sync + 'static,
    {
        let cached = self.clone();

        paginate_with(per_page, move |offset, limit| {
            Box::pin(async move {
                let total = cached
                    .read("page_total", (), || async {
                        Ok(cached.query.paginate::<T>(1).page(u64::MAX).await?.total())
                    })
                    .await?;

                let items = if offset < total {
                    cached
                        .query(|query| query.offset(offset).limit(limit))
                        .get::<T>()
                        .await?
                } else {
                    Vec::new()
                };

                Ok((items, total))
            })
        })
    }

    pub fn simple_paginate<T>(&self, per_page: u64) -> Paginate<SimplePaginator<T>>
    where
        T: FromRow + Serialize + DeserializeOwned + Send + Sync + 'static,
    {
        let cached = self.clone();

        simple_paginate_with(per_page, move |offset, limit| {
            Box::pin(async move {
                cached
                    .query(|query| query.offset(offset).limit(limit))
                    .get::<T>()
                    .await
            })
        })
    }

    pub async fn cursor_paginate<T>(
        &self,
        per_page: u64,
        cursor: Option<&str>,
    ) -> laravel::Result<CursorPage<T>>
    where
        T: FromRow + Serialize + DeserializeOwned + Send + Sync + 'static,
    {
        self.read("cursor_page", (per_page, cursor), || async {
            let paginator = self
                .query
                .cursor_paginate::<T>(per_page)
                .cursor(cursor.unwrap_or(""))
                .await?;

            Ok(cursor_page(paginator))
        })
        .await
    }

    pub fn cursor<T: FromRow + Send + 'static>(&self) -> BoxStream<'static, laravel::Result<T>> {
        self.query.cursor::<T>()
    }

    /// Read ordered table rows one cached page at a time.
    pub fn chunk<T>(&self, size: u64) -> BoxStream<'static, laravel::Result<Vec<T>>>
    where
        T: FromRow + Serialize + DeserializeOwned + Send + Sync + 'static,
    {
        match chunk_bounds(&self.query) {
            Some(bounds) if bounds.ordered && size > 0 => {
                let base = self.clone();

                offset_chunks(bounds, size, move |offset, limit| {
                    let page = base
                        .clone()
                        .query(|query| query.offset(offset).limit(limit));

                    async move { page.get::<T>().await }
                })
            }
            _ => self.query.chunk::<T>(size),
        }
    }

    pub fn lazy<T>(&self, size: u64) -> BoxStream<'static, laravel::Result<T>>
    where
        T: FromRow + Serialize + DeserializeOwned + Send + Sync + 'static,
    {
        flatten(self.chunk::<T>(size))
    }

    /// Use a selected, unique key column and extract its value from the typed row.
    pub fn chunk_by_id<T, K>(
        &self,
        size: u64,
        column: &str,
        descending: bool,
        key: impl Fn(&T) -> K + Send + Sync + 'static,
    ) -> BoxStream<'static, laravel::Result<Vec<T>>>
    where
        T: FromRow + Serialize + DeserializeOwned + Send + Sync + 'static,
        K: IntoExpr + Send + 'static,
    {
        let column = col(column);

        if let Some(bounds) = chunk_bounds(&self.query)
            && size > 0
        {
            return keyset_chunks(
                self.clone(),
                bounds,
                size,
                KeyOrder { column, descending },
                key,
                |page| async move { page.get::<T>().await },
            );
        }

        let order = if descending {
            column.desc()
        } else {
            column.asc()
        };

        self.query.chunk_by_id::<T>(size, order)
    }

    pub fn lazy_by_id<T, K>(
        &self,
        size: u64,
        column: &str,
        descending: bool,
        key: impl Fn(&T) -> K + Send + Sync + 'static,
    ) -> BoxStream<'static, laravel::Result<T>>
    where
        T: FromRow + Serialize + DeserializeOwned + Send + Sync + 'static,
        K: IntoExpr + Send + 'static,
    {
        flatten(self.chunk_by_id(size, column, descending, key))
    }
}

fn flatten<T: Send + 'static>(
    pages: BoxStream<'static, laravel::Result<Vec<T>>>,
) -> BoxStream<'static, laravel::Result<T>> {
    Box::pin(
        pages
            .map_ok(|rows| stream::iter(rows.into_iter().map(Ok)))
            .try_flatten(),
    )
}

fn offset_chunks<T, F, Fut>(
    bounds: ChunkBounds,
    size: u64,
    fetch: F,
) -> BoxStream<'static, laravel::Result<Vec<T>>>
where
    T: Send + 'static,
    F: Fn(u64, u64) -> Fut + Send + 'static,
    Fut: Future<Output = laravel::Result<Vec<T>>> + Send + 'static,
{
    Box::pin(stream::try_unfold(
        Some((bounds.offset, bounds.limit.unwrap_or(u64::MAX))),
        move |state| {
            let page = state.and_then(|(offset, remaining)| {
                let limit = size.min(remaining);

                (limit > 0).then(|| (fetch(offset, limit), offset, limit, remaining))
            });

            async move {
                let Some((page, offset, limit, remaining)) = page else {
                    return Ok(None);
                };

                let rows = page.await?;

                let next = offset
                    .checked_add(limit)
                    .filter(|_| rows.len() as u64 == limit && remaining > limit)
                    .map(|offset| (offset, remaining - limit));

                Ok((!rows.is_empty()).then_some((rows, next)))
            }
        },
    ))
}

struct KeyOrder {
    column: Expr,
    descending: bool,
}

fn keyset_chunks<M, T, K, F, Fut>(
    base: CachedQuery<M>,
    bounds: ChunkBounds,
    size: u64,
    order: KeyOrder,
    key: impl Fn(&T) -> K + Send + Sync + 'static,
    fetch: F,
) -> BoxStream<'static, laravel::Result<Vec<T>>>
where
    M: 'static,
    T: Send + 'static,
    K: IntoExpr + Send + 'static,
    F: Fn(CachedQuery<M>) -> Fut + Send + 'static,
    Fut: Future<Output = laravel::Result<Vec<T>>> + Send + 'static,
{
    let KeyOrder { column, descending } = order;

    let order = if descending {
        column.clone().desc()
    } else {
        column.clone().asc()
    };

    let base = base.query(|query| query.unordered().order_by(order));
    let key = Arc::new(key);

    Box::pin(stream::try_unfold(
        Some((None, bounds.limit.unwrap_or(u64::MAX))),
        move |state| {
            let page = state.and_then(|(after, remaining): (Option<K>, u64)| {
                let limit = size.min(remaining);

                (limit > 0).then(|| {
                    let page = base.clone().query(|query| {
                        let query = query.limit(limit);

                        match after {
                            Some(after) if descending => {
                                query.offset(0).filter(column.clone().lt(after))
                            }
                            Some(after) => query.offset(0).filter(column.clone().gt(after)),
                            None => query.offset(bounds.offset),
                        }
                    });

                    (fetch(page), limit, remaining)
                })
            });

            let key = Arc::clone(&key);

            async move {
                let Some((page, limit, remaining)) = page else {
                    return Ok(None);
                };

                let rows = page.await?;

                let next = if rows.len() as u64 == limit && remaining > limit {
                    rows.last().map(|row| (Some(key(row)), remaining - limit))
                } else {
                    None
                };

                Ok((!rows.is_empty()).then_some((rows, next)))
            }
        },
    ))
}
