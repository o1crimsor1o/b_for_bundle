# Working in B for Bundle

## Layout

- `src/lib.rs`: the library. All behavior lives here so it can be tested without a window.
- `src/bundle.rs`: recipes, planning (which member each file comes from) and building. Its `//!` header lists the rules a
  change must keep: member order is load order, member folders are only read, nothing is half-written.
- `src/ba2.rs`: BA2 reading and writing, copied from B for Brahmin's `src/ba2.rs`. Port fixes between the two copies by hand.
- `src/main.rs`: the eframe/egui window. It only draws and calls the library; builds run on a worker thread.

## Platforms

Every change must work on both Windows and Linux. Use `Path`/`PathBuf` and never build paths with string slashes. Remember
that Windows refuses some file names (see `bundle::check_name`) and that its filesystems ignore letter case. Put a test that
depends on one platform behind `#[cfg(unix)]` or `#[cfg(target_os = "linux")]` with a reason. CI runs everything on both.

## Document each change

- Give every module an opening `//!` description of its responsibility.
- Document every item, public and private: what it does, its parameters and return value where the names do not say, and
  errors (`# Errors`). Explain non-obvious decisions next to the code.
- Give every test a one-line `///` doc stating the behavior it guards.
- Update the README when user-facing behavior changes, and add a `CHANGELOG.md` entry.

## Double-check each change

1. Exercise the changed behavior, including its failure path, in a test. Filesystem tests use `test_util::TempDir`.
2. Run `make check` (Clippy, tests, doc tests, documentation coverage, whitespace) before you report completion.
3. For window changes, draw the page headless in a test (see `texts` in `src/main.rs`) and, when you can, run the app.

## Branches and releases

Work happens on `development`; `main` changes only through pull requests from it. On a release, bump the version in
`Cargo.toml` together with a new `CHANGELOG.md` entry, and tag the merge commit on `main` as `vX.Y.Z`.
