use std::time::Duration;

use laravel::cache::Repository;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::CacheOptions;
use crate::key::CACHE_KEY_NAMESPACE;

const GENERATION_TTL: Duration = Duration::from_secs(10 * 365 * 24 * 60 * 60);

fn tag_key(options: &CacheOptions, tag: &str) -> String {
    let mut digest = Sha256::new();

    for part in [&options.scope, tag] {
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part);
    }

    let hash = hex::encode(digest.finalize());

    format!("{CACHE_KEY_NAMESPACE}:tag:{hash}")
}

pub(crate) async fn generations(
    repository: &Repository,
    options: &CacheOptions,
    tags: &[&str],
) -> laravel::Result<Vec<String>> {
    if tags.is_empty() {
        return Ok(Vec::new());
    }

    let keys = tags
        .iter()
        .map(|tag| tag_key(options, tag))
        .collect::<Vec<_>>();

    let values: Vec<Option<String>> = repository.many(&keys).await?;
    let mut generations = Vec::with_capacity(keys.len());

    for (key, value) in keys.iter().zip(values) {
        let generation = match value {
            Some(value) => value,
            None => {
                let candidate = Uuid::new_v4().simple().to_string();

                if repository.add(key, &candidate, GENERATION_TTL).await? {
                    candidate
                } else {
                    repository.get(key).await?.unwrap_or(candidate)
                }
            }
        };

        generations.push(generation);
    }

    Ok(generations)
}

pub(crate) async fn flush(
    repository: &Repository,
    options: &CacheOptions,
    tags: &[&str],
) -> laravel::Result<()> {
    for tag in tags {
        repository
            .put(
                &tag_key(options, tag),
                Uuid::new_v4().simple().to_string(),
                GENERATION_TTL,
            )
            .await?;
    }

    Ok(())
}
