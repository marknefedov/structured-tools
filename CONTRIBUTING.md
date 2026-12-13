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

1. Set `package.version` in [Cargo.toml](Cargo.toml) following
   [Semantic Versioning](https://semver.org/).
2. Run `cargo check` to update [Cargo.lock](Cargo.lock). Commit both files
   and merge into `master`.
3. Fetch `origin/master` and verify the release commit. Tag it as
   `vMAJOR.MINOR.PATCH` and push that tag. The example assumes the tip of
   `origin/master` is the release commit for version 0.1.2.

   ```sh
   git fetch origin master
   git log -1 origin/master
   git tag v0.1.2 origin/master
   git push origin v0.1.2
   ```

GitHub Actions checks the tag against `structured-tools --version` on each
platform. After all checks pass it attests the four archives, signs the
Packslip manifest and publishes the archives, manifest and `SHA256SUMS`
to GitHub Releases.
