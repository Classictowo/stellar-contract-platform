# Roadmap

This roadmap lists real, unimplemented work derived from the current
architecture. It is not a promise of dates. Concrete tasks are tracked as
GitHub issues.

## Near term

- Extend the opt-in live HTTPS RPC transport (wired into CLI `deployment
  inspect`, `verify artifact`, `verify interface`, and `events` behind
  `--features live`) to `verify batch` and the REST API; see
  [deployment.md](deployment.md#live-https-transport).

## Medium term

- Markdown report generation for inspection and compatibility results (the diff
  renderer already exists; see [interface-diff.md](interface-diff.md)).
- Additional hash algorithms / selectable fingerprints.
- More audit rules, each with a documented rationale.

## Longer term

- Reproducibility workflow (rebuild and compare), distinct from metadata
  comparison; see [reproducibility.md](reproducibility.md).
- Multi-provider RPC support and caching.
- A fuzzing target for the events parser (the spec, WASM, and interface
  diff/compat targets already run in CI; see [testing.md](testing.md#fuzzing)).
- crates.io packaging for the workspace (the tag-driven binary release workflow
  is already in place).

## Non-goals

- Executing contract code.
- Acting as a security auditor.
- Replacing the Stellar CLI, SDKs, or binding generators.
