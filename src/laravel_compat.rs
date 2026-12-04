use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use laravel::db::{self, AnyConnection, Builder};

/// Compatibility checks for the pinned Laravel Rust 0.2.0 builder.
///
/// The framework exposes SQL and bindings, but hides its read routing and lock settings.
/// Its builder's Debug representation ends with those fields even when SQLite omits the
/// lock from the compiled SQL. If that representation changes, skip caching.
pub(crate) async fn read_connection<M>(
    query: &Builder<M>,
) -> laravel::Result<Option<AnyConnection>> {
    let state = format!("{query:?}");

    if !state.ends_with(", lock: None }, use_write_connection: false }")
        || state.contains("lock: Some(")
    {
        return Ok(None);
    }

    let source = format!("{:?}", query.on);

    let connection = if source == "Default" {
        db::default_connection()?
    } else if let Some(name) = source
        .strip_prefix("Named(")
        .and_then(|name| name.strip_suffix(')'))
    {
        let Ok(name) = serde_json::from_str::<String>(name) else {
            return Ok(None);
        };

        db::connection(&name)?
    } else {
        // Standalone connections may all be named "on-demand", with different databases.
        return Ok(None);
    };

    if connection.configuration().read.is_some() || in_transaction().await {
        return Ok(None);
    }

    Ok(Some(connection))
}

/// Bounds and ordering used by Laravel's chunk readers.
pub(crate) struct ChunkBounds {
    pub ordered: bool,
    pub limit: Option<u64>,
    pub offset: u64,
}

pub(crate) fn chunk_bounds<M>(query: &Builder<M>) -> Option<ChunkBounds> {
    // Read the last fields of the outer select. Nested selects precede these bounds.
    let state = format!("{query:?}");
    let (order, tail) = state.rsplit_once(", limit: ")?;
    let (limit, tail) = tail.split_once(", offset: ")?;
    let (offset, _) = tail.split_once(", lock: ")?;
    let (_, order) = order.rsplit_once(", order_by: ")?;

    Some(ChunkBounds {
        ordered: order != "[]",
        limit: optional_number(limit)?,
        offset: optional_number(offset)?.unwrap_or_default(),
    })
}

fn optional_number(field: &str) -> Option<Option<u64>> {
    match field {
        "None" => Some(None),
        field => Some(Some(
            field
                .strip_prefix("Some(")?
                .strip_suffix(')')?
                .parse()
                .ok()?,
        )),
    }
}

/// An after-commit callback runs inline only when the current task has no transaction.
/// Inside a transaction this registers a no-op until commit or rollback.
pub(crate) async fn in_transaction() -> bool {
    let ran = Arc::new(AtomicBool::new(false));
    let callback = Arc::clone(&ran);

    let registered = db::after_commit(move || async move {
        callback.store(true, Ordering::SeqCst);

        Ok(())
    })
    .await;

    registered.is_err() || !ran.load(Ordering::SeqCst)
}
