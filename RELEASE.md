# Release Guide

## Pre-flight

- replace repository placeholders in `Cargo.toml`
- verify the package name is available on crates.io
- update `CHANGELOG.md`
- after bumping the version, run `scripts/python-package-check.sh`: the
  manifests `README.md` and `docs/python-bundles.md` show name the version,
  the bundle hashes in `README.md` follow from it, and the failing tests
  print what each has become
- ensure CI is green
- run the macOS and the Windows checks on the commit to release, since no
  pull request runs them ([docs/ci.md](docs/ci.md#windows-and-macos)). GitHub
  starts them at the head of a branch or a tag, so name one whose head is
  that commit, and publish only once a run of each workflow, of that very
  commit, reads `success`:

  ```bash
  gh workflow run macos.yml --ref <branch or tag>
  gh workflow run windows.yml --ref <branch or tag>
  # from the checkout to release
  gh run list --workflow macos.yml --commit "$(git rev-parse HEAD)"
  gh run list --workflow windows.yml --commit "$(git rev-parse HEAD)"
  ```

## Local release check

```bash
./scripts/release-check.sh
cargo package --list
cargo publish --dry-run --locked
```

## Publish

Either authenticate locally with `cargo login`, or set `CARGO_REGISTRY_TOKEN`.

```bash
cargo publish --locked
```

Or from CI: `publish.yml` runs `./scripts/release-check.sh`, which ends in
`cargo publish --dry-run`, then `cargo publish --locked` with the
`CARGO_REGISTRY_TOKEN` secret, on a maintainer's dispatch alone. A dispatch
is a dry run unless it sets `dry-run` to `false`: it then publishes nothing,
and no step is handed the token. Every run waits for the reviewers of the
`crates-io` environment, so create that environment, with a required
reviewer, before the first dispatch, and keep the token among its secrets,
where only a run they approved can read it
([docs/ci.md](docs/ci.md#runners-and-untrusted-code)).

```bash
# the release check and its dry run: nothing is published
gh workflow run publish.yml
# the release check, then the crate published
gh workflow run publish.yml -f dry-run=false
```

`publish.yml` publishes the commit its branch is at when it is dispatched,
and `main` may have moved since the macOS and the Windows checks ran. So the
reviewer of a run that publishes approves it only where both passed on that
run's own commit:

```bash
sha=$(gh run view <publish run> --json headSha --jq .headSha)
gh run list --workflow macos.yml --commit "$sha"
gh run list --workflow windows.yml --commit "$sha"
```

A run that fails once its publish step has started may still have
published, and crates.io refuses a version it already holds. So a second
dispatch cannot mend the first, and where AWS takes the run's Spot runner
back after the upload, the attempt that RunsOn starts in its place fails
the same way. Before dispatching again, look the version up on crates.io:
if it is there, the release is out.

This publishes the `quantforge` crate alone. `quantforge-py`, the Python
package's crate, is a workspace member that cargo refuses to publish; its
wheels go to PyPI, which this guide does not cover yet
([docs/python-package.md](docs/python-package.md)). CI's `wheel` legs build
the wheel of each platform as a release would publish it, the macOS one in
the run of `macos.yml` and the Windows one in that of `windows.yml`, test it,
and keep each that passed with the run
([docs/ci.md](docs/ci.md#the-wheels)).

## Smoke test

After publishing:

```bash
cargo install quantforge --locked
quantforge --help
```
