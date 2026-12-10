# Contributing to Open Drive

## Build and test

```sh
cargo run --release            # server on http://127.0.0.1:3000
cargo test --workspace         # unit + integration tests
cargo fmt --all                # format before committing
cargo clippy --workspace --all-targets -- -D warnings
```

Frontend:

```sh
rustup target add wasm32-unknown-unknown
cargo install trunk --version 0.22.2 --locked
cd crates/frontend && trunk build
```

E2E (Playwright) lives in `tests/e2e/`; CI starts the real server and
runs it. See `.github/workflows/ci.yml` for the exact commands.

## The §6 rules (doc 02, mandatory — a violation is a defect)

1. **No unexplained magic numbers.** Every numeric constant is named and
   documented with units in `crates/core/src/config.rs` — the single
   authoritative config/defaults module. A bare numeric literal in
   business logic is a violation.
2. **No hardcoded user-facing strings.** All UI text lives in the
   frontend locale files (`crates/frontend/locales/`); server messages
   are stable error codes, never prose.
3. **No hardcoded environment-dependent values or secrets.** Hosts,
   ports, paths, URLs and secrets come from `Config` / `OPEN_DRIVE_*`
   environment variables. Never commit a secret.
4. **One central config module.** If a default already exists in
   `config.rs`, reuse it — never redefine the same value elsewhere.
5. **Data separate from code.** Format tables, presets, MIME/category
   mappings, compression presets and event catalogues live in dedicated
   data/config files (e.g. `crates/core/data/`), never inline in a
   handler or service.

Phase 5 runs a full §6 compliance audit (violations list with file and
line) and the project is not "done" while any violation remains open.

## Workflow

- One GitHub repository per project; this repo is `aboudeif/open-drive`.
- Keep commits focused; update `CHANGELOG.md` under `[0.1.0] -
  Unreleased` for user-visible changes.
- Do not commit `target/`, `dist/`, `data/`, `.env`, or `*.sqlite*`
  (see `.gitignore`).
- `Cargo.lock` is committed and pinned; the CI lockfile job regenerates
  it when absent or out of date (local Cargo exists — see
  `COMPLIANCE.md` §2).
