# Releasing

Releases are built by `.github/workflows/release.yml` from a `vX.Y.Z` tag. Each one
publishes, for Linux x86_64 and Apple silicon Macs:

- `hubness-X.Y.Z-<target>-full.tar.gz` — hubness with the web app inside;
- `hubness-X.Y.Z-<target>-client.tar.gz` — the same binary under the name of the former
  client build (up to 0.4.9), so its `hubness update` moves it onto the one build;
- a `.sha256` next to each archive, `SHA256SUMS`, its signature `SHA256SUMS.minisig` and
  `VERSION`.

## The release key

`SHA256SUMS` is signed with [minisign](https://jedisct1.github.io/minisign/) in the `Publish`
job, with the secret key in the repository secret `MINISIGN_SECRET_KEY`. The public key is
`minisign.pub` at the repository root: `hubness update` has it built in and installs an
archive only when the signature checks out and the archive matches its line of
`SHA256SUMS`; `install.sh` carries the same key and checks it only when `minisign` is
installed (without it the installer says that the signature is not checked). With minisign,
a release from `FIRST_SIGNED` on that has no `SHA256SUMS.minisig` is refused: deleting the
signature is no way around it. `FIRST_SIGNED` — the first signed release — is one constant in
`install.sh` and one in `crates/core/src/version.rs` (a test keeps them equal); a pre-release
of that very version counts as made before signing.
A checksum alone proves only that the download is intact — whoever can replace release assets
can replace the checksum too.

The key protects against someone who can change release assets but not the workflow (a leaked
token with release access). Anyone who can push a workflow change can use the secret, so keep
the repository's write access, branch protection and the actions used in `release.yml` tight.

Setting it up (once; a key without a password, since CI signs unattended):

```sh
minisign -G -W -p minisign.pub -s ~/.minisign/hubness.key
gh secret set MINISIGN_SECRET_KEY < ~/.minisign/hubness.key
# commit minisign.pub; keep a backup of hubness.key outside this machine
```

The workflow refuses to publish without the secret, and checks the signature against
`minisign.pub` before publishing, so a secret that doesn't match the built-in key fails the
release instead of shipping one that `hubness update` would refuse.

Rotating it: add the new public key as another line of `minisign.pub` (every non-comment line
is accepted) and release with the old key; once that release is out, sign with the new key and
drop the old line. A lost key can't be rotated this way: users then reinstall with
`install.sh` once.

## Steps

1. On a `release/X.Y.Z` branch from `develop` (Git Flow, see CONTRIBUTING.md), bump the
   version:
   - `version` under `[workspace.package]` in `Cargo.toml`, and the `=X.Y.Z` pins of the
     workspace crates under `[workspace.dependencies]`; run `cargo build` to update
     `Cargo.lock`;
   - `version` in `package.json`, `apps/server/package.json`, `apps/web/package.json` and
     `packages/shared/package.json`.
2. Add the release to `CHANGELOG.md`.
3. Commit (`chore: release X.Y.Z`), merge into `main` and back into `develop`.
4. Tag `main` and push the tag:

   ```sh
   git tag vX.Y.Z && git push --tags
   ```

The workflow fails early when the tag doesn't match the version in `Cargo.toml`. A tag with a
`-` (`v0.3.0-rc.1`) becomes a pre-release; GitHub's "latest" release, and so `install.sh` and
`hubness update`, skip pre-releases (install one with `--version 0.3.0-rc.1`).

## How installs pick it up

- `install.sh` and `hubness update` read `releases/latest/download/VERSION` (a plain file,
  no API rate limits) and download the `-full` archive of their own target, checking it
  against the signed `SHA256SUMS` (`hubness update` refuses a release without a valid
  signature, so it can't go back to a release made before signing; `install.sh --version`
  can, and without minisign `install.sh` checks only the checksum of any release).
- `hubness update --check` exits with 10 when a newer release exists; `hubness update`
  replaces the running binary and restarts the hub service when it runs.
- `hubness --version` and `hubness server status` mention a newer release from a cached
  check (`~/.cache/hubness/update-check`, refreshed at most once a day by `server status`).

To try the update path without publishing anything, point `HUBNESS_RELEASE_URL` at a folder
with the same layout (`latest/download/VERSION`, `download/vX.Y.Z/<archives>`, `SHA256SUMS`
and `SHA256SUMS.minisig`), as a `file://` URL or over local HTTP, and sign it with your own key
given in `HUBNESS_RELEASE_PUBKEY`; `install.sh` honors the same variables.
