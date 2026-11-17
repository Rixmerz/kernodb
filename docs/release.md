# Releasing Kerno binaries

Pushing a tag `v*` runs [`.github/workflows/release.yml`](../.github/workflows/release.yml). It builds `kerno` (`crates/kerno-cli`) and `kerno-mcp` (`crates/kerno-mcp`) in release mode, packages one archive per target and attaches them to a GitHub release.

| Target | Runner | Archive |
|---|---|---|
| `x86_64-unknown-linux-gnu` | `ubuntu-latest` | `.tar.gz` |
| `aarch64-unknown-linux-gnu` | `ubuntu-24.04-arm` | `.tar.gz` |
| `x86_64-apple-darwin` | `macos-15-intel` | `.tar.gz` |
| `aarch64-apple-darwin` | `macos-latest` | `.tar.gz` |
| `x86_64-pc-windows-msvc` | `windows-latest` | `.zip` (best effort, see below) |

Each runner is native for its target, so no cross linker is involved. The `ubuntu-24.04-arm` runner is free only for public repositories; on a private one, use a paid larger runner or cross-compile.

Each archive is named `kerno-<tag>-<target>` and holds `kerno`, `kerno-mcp`, `LICENSE-APACHE`, `LICENSE-MIT` and `README.md`. The release also carries one `<archive>.sha256` per archive and a combined `SHA256SUMS`.

## Steps

1. Make sure `main` is green (CI workflow) and holds what you want to ship.
2. Update `version` in `[workspace.package]` of `Cargo.toml` if the release should report a new one, commit it and merge it. The workflow does not compare the tag with it.
3. Tag the commit and push the tag:

   ```sh
   git tag v0.1.0
   git push origin v0.1.0
   ```

   A tag with a hyphen (`v0.1.0-rc1`) is published as a pre-release.
4. Watch the **Release** run in the Actions tab. The `release` job starts only when every `build` job has finished.
5. Open the release, check the notes (they are generated from the merged pull requests) and that every archive and `SHA256SUMS` are attached.

If a build fails, fix it on `main`, delete the tag (`git push --delete origin v0.1.0`, `git tag -d v0.1.0`) and tag again. If the `release` job already created the release, delete it in the GitHub UI first.

## Verifying a download

```sh
sha256sum -c kerno-v0.1.0-x86_64-unknown-linux-gnu.tar.gz.sha256   # Linux
shasum -a 256 -c kerno-v0.1.0-aarch64-apple-darwin.tar.gz.sha256   # macOS
```

On Windows: `(Get-FileHash kerno-v0.1.0-x86_64-pc-windows-msvc.zip).Hash` and compare it with the `.sha256` file. The checksums prove the archive is the one the workflow produced; they are not a signature.

## Known limitation: Windows

`kerno-core`'s `StdVfs` is Unix only (`std::os::unix::fs::FileExt` in `crates/kerno-core/src/vfs/std_fs.rs`, not behind a `cfg`), so `kerno` and `kerno-mcp` do not compile for `x86_64-pc-windows-msvc` today. The Windows entry has `continue-on-error: true`: its failure does not block the release, which then ships without a `.zip` and without that line in `SHA256SUMS`. A red Windows job in an otherwise green run is this. Once `StdVfs` supports Windows, remove `experimental: true` from the matrix entry, and the `continue-on-error` line with its `ponytail:` comment, so a Windows failure blocks the release again.

## Checking the workflow without releasing

The workflow runs only on a tag, so to check a change to it without cutting a release:

```sh
actionlint .github/workflows/release.yml
cargo build --release --locked -p kerno-cli -p kerno-mcp
```

The first validates the YAML and the expressions; the second is the exact build step, for the host target.
