# Contributing to structured-tools

Create a `feature/<name>` branch from `master` and open a pull request back
to `master`. Use stable Rust with rustfmt and Clippy.

## Run the checks

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo test --release --locked --test multiplex --test features --test shims
```

The integration binaries double as scripted language servers. No external
language server installation is required.

| Suite | Coverage |
| --- | --- |
| [Unit tests](src/) | LSP framing, URIs, position encodings, buffer replay, symbol resolution, edit validation and shim classification |
| [Multiplexing](tests/multiplex.rs) | Concurrency, reply routing, worktree isolation, timeouts, disconnects, crash recovery and shutdown |
| [Features](tests/features.rs) | Editor and MCP sharing, unsaved buffers, callbacks, conflict isolation, diagnostics and guarded edits |
| [Shims](tests/shims.rs) | CLI operations, ownership, passthrough, recursion guards and sharing through launchers |

[CI](.github/workflows/ci.yml) runs on Windows x64, Linux x64 and ARM64, and
macOS ARM64 with stable Rust and [mr-boxington](https://github.com/jdx/mr-boxington).

## Publish a release

Increase `package.version` in [Cargo.toml](Cargo.toml) to the next stable
[SemVer](https://semver.org/) version. Run `cargo check` to update
[Cargo.lock](Cargo.lock) and merge both files into `master`. Pushes that
leave the version unchanged run CI without publishing.

GitHub Actions checks `structured-tools --version` on all four platforms.
Once all checks pass, it tags the tested commit as `vMAJOR.MINOR.PATCH`
and publishes the attested archives, signed Packslip manifest and
`SHA256SUMS` to GitHub Releases.

If publishing fails, rerun the failed jobs on the original version bump.
