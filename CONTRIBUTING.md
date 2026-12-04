# Contributing

Install the Rust commit-message validator and enable the Git hooks in each clone.

```sh
COMMITLINT_NO_INSTALL=1 cargo install --locked --version '=2.1.0' \
  --root target/git-hooks cargo-commitlint
git config --local core.hooksPath .githooks
```

- `pre-commit` formats the staged Rust source and includes the formatting in
  the commit. Unstaged edits in partially staged files stay in the working tree.
- `commit-msg` uses [cargo-commitlint](https://github.com/quinnjr/cargo-commitlint)
  with the Conventional Commits preset, for example `feat(cache): add tag support`.
- `pre-push` checks formatting, builds all targets with all features, and
  runs the package and formatter tests against each distinct commit being pushed.
  Set both `QC_PROBE_PG_URL` and `QC_PROBE_REDIS_URL` to include the service test.

Run the formatter and test suite from the repository root.

```sh
cargo format --check
cargo test --locked --all-features
cargo run --locked --example post_query
```

Use `cargo format` to apply rustfmt and the repository's spacing rules. The
example counts SQL reads across an uncached read, a cache fill, a warm read,
and a bypass.

Use disposable services for the PostgreSQL and Redis integration test.

```sh
QC_PROBE_PG_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres \
  QC_PROBE_REDIS_URL=redis://127.0.0.1:6379/ \
  cargo test --locked --features database-postgres,redis --test postgres_redis -- --ignored
```
