# Distribution drafts (not submitted)

Package definitions for channels that live **outside** this repository. They are
drafts: each one needs the maintainer's own account on that channel to submit, and
nothing here is published automatically. The channels this repository ships itself
(GitHub release tar.gz/zip/deb/rpm/AppImage, `install.sh`/`install.ps1`, and the
Homebrew tap `singhpratech/tap`) are described in
[docs/packaging/installing.md](../docs/packaging/installing.md).

Every draft installs the whole product: `gpuviewer` (CLI/TUI), `gpuviewer-gui` and
`gpuviewer-tray`. Like the deb/rpm, none of them declares an NVIDIA dependency:
`libnvidia-ml.so.1` is dlopen'd at runtime and gpuviewer degrades gracefully without it.

| Draft | Channel | Needs to submit |
|---|---|---|
| [`aur/PKGBUILD`](aur/PKGBUILD) + [`aur/.SRCINFO`](aur/.SRCINFO) | AUR package `gpuviewer-bin` (prebuilt release tarball) | an AUR account with an SSH key; `git push` to `ssh://aur@aur.archlinux.org/gpuviewer-bin.git` |
| [`winget/manifests/s/singhpratech/gpuviewer/0.3.0/`](winget/manifests/s/singhpratech/gpuviewer/0.3.0/) | winget (`winget install singhpratech.gpuviewer`) | a GitHub account to open a PR against `microsoft/winget-pkgs` (or `wingetcreate submit`) |

[`homebrew-tap/`](homebrew-tap/) is different: the tap already exists, and its `bump.yml`
moves the formula when it is run by hand on release day (a daily schedule is only a
backstop GitHub may delay or skip). That directory stages its next workflows (SHA-pinned
actions, bump on the release's `repository_dispatch`, a CI-exercised bump path) until the
owner copies them over and adds the dispatch secret — its README says how. Until then a
release does not bump the formula by itself.

## Before submitting, per release

1. Publish the GitHub release first. Both drafts download its assets.
2. Replace the `REPLACE_WITH_SHA256_…` placeholders with the hashes from the release's
   own `SHA256SUMS-<target>` assets. Do not re-hash a download.
3. AUR: bump `pkgver` (reset `pkgrel=1`), build and install in a clean chroot
   (`extra-x86_64-build`), run `namcap` on the package to confirm the GUI's runtime
   libraries (the `optdepends` are the expected iced/winit set, not yet checked against
   a real 0.3.0 binary), then `makepkg --printsrcinfo > .SRCINFO`.
4. winget: copy the directory to a new version number, update `PackageVersion`,
   `InstallerUrl`, `InstallerSha256` and `ReleaseNotesUrl`, add `ReleaseDate`, then
   `winget validate --manifest <dir>` and a test install in Windows Sandbox.
   `wingetcreate update singhpratech.gpuviewer --version <ver> --urls <zip url>` does
   the same once the first version is accepted.

The release asset names these drafts point at are a stable contract, checked by
`tools/verify-release-assets.sh` in `release.yml`. The drafts' version is pinned to the
workspace version by `crates/tui/tests/packaging.rs`.
