# Contributing to structured-tools

Create a `feature/<name>` branch from `master` and open a pull request back
to `master`. Use stable Rust with rustfmt and Clippy.

## Run the checks

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
```

Run only the [integration tests](tests/integration.rs) with
`cargo test --locked --test integration`. The test program is also the
scripted language server, so nothing else needs installing. Add part of a
test's name to run just that one, and set `ST_TEST_BINARY` to an absolute
path to test another build.

Before changing how references are resolved or explained, also try `refs`
and `rename` on a large repository and compare with a list from its compiler.

[CI](.github/workflows/ci.yml) tests pull requests, pushes to `master` and
manual runs on Windows x64, Linux x64, Linux ARM64 and macOS ARM64 with
stable Rust and [mr-boxington](https://github.com/jdx/mr-boxington).

## Publish a release

Increase `package.version` in [Cargo.toml](Cargo.toml) to the next stable
[SemVer](https://semver.org/) version. Run `cargo check` to update
[Cargo.lock](Cargo.lock) and merge both files into `master`. Pushes that
leave the version unchanged run CI without publishing.

GitHub Actions checks `st --version`, runs the integration suite
against each release executable and verifies the extracted archives on all four platforms.
Once all checks pass, it tags the tested commit as `vMAJOR.MINOR.PATCH`
and publishes the attested archives, signed Packslip manifest and
`SHA256SUMS` to GitHub Releases.

If publishing fails, rerun the failed jobs on the original version bump.
