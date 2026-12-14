# AGENTS.md

## Overview

ESO Addon Manager — cross-platform GUI app (egui/eframe) for managing The Elder Scrolls Online addons. SQLite via SeaORM for local storage. Cargo workspace with 7 members.

## Workspace Layout

| Crate | Role |
|---|---|
| Root (`eso-addon-manager`) | Main GUI binary. Entrypoint `src/main.rs`. Views in `src/views/`. |
| `core` (`eso-addons-core`) | Business logic: API client, addon service, config, DB access. `service/` is split by concern: `folders`, `git`, `scan`, `install`, `dependencies`, `library`, `maintenance`, `minion`, `backup`, with shared helpers in `fs_util` and `result`. |
| `entity` | **Generated** SeaORM entity structs. Do not edit by hand. |
| `migration` | SeaORM SQLite migrations. Add new files here for schema changes. |
| `bbcode` | BBCode tokenizer / parser / AST (library). |
| `bbcode-egui` | Renders BBCode AST into egui widgets. |
| `tools` | Dev-only binaries (`scan_corpus`). `publish = false`. |

Editions: the root crate, `bbcode`, `bbcode-egui` and `tools` use Rust 2024; `core`, `entity` and `migration` use 2021.

## Essential Commands

```bash
# Run the app (GUI)
cargo run -p eso-addon-manager

# Full CI-style check (check -> fmt -> clippy -> test)
./check.sh

# Individual steps
cargo check --workspace --all-targets
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-targets --all-features
cargo test --workspace --doc
```

Run a single package: add `-p <crate>` (e.g. `cargo test -p bbcode`).

## SeaORM Entity & Migration Workflow

`entity/` contains auto-generated code. After changing a migration or schema:

```bash
# Requires DATABASE_URL pointing at a database with the migrations applied
sea-orm-cli generate entity -o entity/src
```

New migrations go in `migration/src/` with the `m<YYYYMMDD>_<HHMMSS>_<name>.rs` naming convention. See existing files for the pattern.

## Database

SQLite at `<platform config dir>/eso-addons/addons.db` (`~/.config/eso-addons/addons.db` on Linux), created on startup. `DATABASE_URL` is **not** read by the app; it is only used by `sea-orm-cli` when regenerating entities. `.env` is gitignored and may hold it for local tooling, e.g.:

```
DATABASE_URL=sqlite://<path-to-your-local-db>/addons.db
```

CI does not need a database; core tests use in-memory SQLite.

## Pre-commit Hooks

`.pre-commit-config.yaml` runs `cargo fmt`, `cargo check`, `markdown-toc`, and the standard trailing-whitespace / end-of-file / YAML checks. Install with `pre-commit install` or run manually with `pre-commit run --all-files`.

## AppImage Build (Linux releases)

Requires `cargo-zigbuild` and `ziglang==0.16.0` (installed via `pip3`). Builds with glibc 2.28 floor.

```bash
# Build
./scripts/build-appimage.sh

# Smoke test (X11 + Wayland, needs xvfb/weston)
./scripts/smoke-deps.sh   # install deps (CI helper, uses sudo)
./scripts/smoke-appimage.sh
```

The smoke test sets `ESO_ADDONS_SMOKE_TEST=1` so the app renders one frame, prints a marker, then exits.

## macOS Releases

Universal binary built by merging `aarch64-apple-darwin` and `x86_64-apple-darwin` via `lipo`. See `.github/workflows/release.yml` job `build_macos_universal`.

## Release Profile

`Cargo.toml` release profile: `opt-level = 'z'`, LTO, single codegen unit, `panic = 'abort'`, stripped. Optimized for small binary size.

## Test Fixtures

`test-addons/` is a local, gitignored collection of sample addons for manual testing. The checked-in tests use temporary directories and in-memory SQLite, so don't rely on `test-addons/` in CI.

## Gotchas

- CI sets `RUSTFLAGS=-D warnings` and `RUSTDOCFLAGS=-D warnings`. Any warning is a CI failure.
- `entity/` is generated — never hand-edit those files. Regenerate instead.
- The binary name is `eso-addon-manager` (not `eso-addons`).
- SQLite foreign keys are enabled on every app connection; migrations that rebuild tables must toggle `PRAGMA foreign_keys` themselves (see `migration/src/m20261214_000002_multi_folder_integrity.rs`).
