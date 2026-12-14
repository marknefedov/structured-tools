# Contributing to structured-tools

Create a `feature/<name>` branch from `master` and open a pull request back
to `master`. Use stable Rust with rustfmt and Clippy.

## Run the checks

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
```

Run just the parallel [integration suite](tests/integration.rs) with
`cargo test --locked --test integration`. The test driver doubles as a
scripted language server, so no external server installation is required.
Set `STRUCTURED_TOOLS_TEST_BINARY` to an absolute executable path to test
a specific build with the same driver.

| Suite | Coverage |
| --- | --- |
| [Unit tests](src/) | LSP framing, URIs, position encodings, buffer replay, symbol resolution, edit validation and shim classification |
| [Integration tests](tests/integration.rs) | Editor and MCP sharing, tools, guarded edits, project isolation, broker recovery, shim ownership and passthrough |

For optional tests with installed language servers and pinned repositories,
see [language server checks](docs/benchmarks.md#language-server-checks).

[CI](.github/workflows/ci.yml) tests pull requests, pushes to `master` and
manual runs on Windows x64, Linux x64, Linux ARM64 and macOS ARM64 with
stable Rust and [mr-boxington](https://github.com/jdx/mr-boxington).

## Publish a release

Increase `package.version` in [Cargo.toml](Cargo.toml) to the next stable
[SemVer](https://semver.org/) version. Run `cargo check` to update
[Cargo.lock](Cargo.lock) and merge both files into `master`. Pushes that
leave the version unchanged run CI without publishing.

GitHub Actions checks `structured-tools --version`, runs the integration suite
against each release executable and verifies the extracted archives on all four platforms.
Once all checks pass, it tags the tested commit as `vMAJOR.MINOR.PATCH`
and publishes the attested archives, signed Packslip manifest and
`SHA256SUMS` to GitHub Releases.

If publishing fails, rerun the failed jobs on the original version bump.
