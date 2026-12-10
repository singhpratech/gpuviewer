# Homebrew tap: pending changes (not yet applied)

The tap is a separate repository, `singhpratech/homebrew-tap`. This directory is a full
copy of the files that repository should hold, with three changes that cannot be pushed
from here:

1. **Every action pinned to a full commit SHA** (`actions/checkout`, and
   `Homebrew/actions/setup-homebrew`, which the tap used at `@main`). Both workflows run
   with `contents: write` on push; a moved branch must not change what runs.
2. **`bump.yml` also runs on `repository_dispatch` `gpuviewer-release`**, which this
   repository's `.github/workflows/tap-dispatch.yml` sends when a release is published.
   The formula then follows a release within minutes; the daily schedule stays as the
   safety net. The payload's tag is only logged: the version is always re-read from the
   API and every hash from the release's own `SHA256SUMS-<target>` files.
3. **`test.yml` exercises the bump path on every push and weekly** (`bump-path` job):
   the real download + rewrite, re-bumping the formula to its own version, must
   reproduce it byte for byte. A bump path that rotted fails before a release needs it.

`.github/scripts/` and `Formula/gpuviewer.rb` are unchanged copies (the formula as of
v0.2.2), included so the bump script's unit tests run here too
(`crates/tui/tests/packaging.rs` pins the pins). Re-bump exercise run on 2026-12-09
against the real v0.2.2 release: reproduced byte for byte.

## To apply (owner)

```sh
git clone https://github.com/singhpratech/homebrew-tap && cd homebrew-tap
cp -r ../gpuviewer/packaging/homebrew-tap/.github .   # workflows + scripts
git diff                                              # review: pins, dispatch, bump-path
git commit -am "pin actions, bump on release dispatch, test the bump path" && git push
```

Do not copy `Formula/gpuviewer.rb` back over a newer tap formula. Then add the
repository secret `HOMEBREW_TAP_DISPATCH_TOKEN` here (fine-grained token, repository
`singhpratech/homebrew-tap` only, Contents: read and write). Without it (or before the
workflows above are copied), `tap-dispatch.yml` cannot reach a listener: the formula moves
only when `bump.yml` is dispatched by hand (`gh workflow run bump.yml -R
singhpratech/homebrew-tap`, the release checklist's Homebrew step) or when its daily
schedule fires, which GitHub may delay or skip.

The automatic path is live once a release's bump shows up in the tap's Actions as a
`repository_dispatch` run without anyone dispatching it by hand.
