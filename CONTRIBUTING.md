# Contributing to Jafari Storage

Thank you for helping build Jafari Storage.

## Ground rules

1. **Data integrity first.** A change that can lose, corrupt or silently
   misreport data is not accepted, however fast it is.
2. **Tests prove claims.** New behaviour needs tests. New S3 or JTP
   capabilities are advertised (compatibility table, `/jtp/v1/capabilities`)
   only once they are tested.
3. **No home-grown cryptography, TLS, transport or compression.**
4. **Acyclic crates.** Dependencies point towards `storage-core`. Do not
   create a crate until it holds real code.
5. **Security by design.** Validate input at the boundary, keep everything
   bounded (bodies, lists, queues, concurrency), and never log secrets.

## Workflow

1. Open an issue or discussion for non-trivial changes before writing code.
2. Branch from `main`; keep pull requests focused.
3. Before pushing:
   ```bash
   cargo fmt --all
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```
4. Update docs that your change affects: `ARCHITECTURE.md`, the S3
   compatibility table, `config/default.toml`, `CHANGELOG.md`.

## Commit messages

Use the imperative mood with a short scope prefix, for example:

```
engine: fsync shard directory after first creation
s3: support encoding-type=url in ListObjectVersions
```

## Pull request checklist

- [ ] Tests added or updated, and the whole suite passes
- [ ] No new `unsafe`, `unwrap()` on untrusted input, or unbounded allocation
- [ ] Error paths clean up (staging files, pending blobs, permits)
- [ ] Docs and changelog updated
