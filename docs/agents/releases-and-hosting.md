# Releases and hosting

Version bumps, signed builds, the updater, the install scripts, the web app and the servers. Read it before releasing or
deploying. **Tagging, publishing, deploying and anything on the VM are the owner's calls.**

## Release checklist

Versions live in several places; a test keeps only the first two equal.

1. `frontend/pubspec.yaml`: `version: X.Y.Z+N`. **Raise N every release**: Sparkle and the Store compare it.
2. `appVersion` in `frontend/lib/core/config/version.dart`.
3. `TERMS-DEV.md`, the README badge, `docs/ROADMAP.md`, and `VERSION` in `.github/workflows/dev-builds.yml`.
4. A `CHANGELOG.md` section and a `releaseNotes` entry in `frontend/lib/features/updates/domain/whats_new.dart`.
5. Merge to `main`, then tag `v<version>` there. `.github/workflows/release.yml` builds, signs and makes a **draft**
   GitHub Release.
6. By hand: publish the draft, then bump the Homebrew cask (`xuckless/homebrew-tap`). Neither happens by itself.

Copy follows the owner's marketing plan: no pricing, nothing about the vault, desktop control is "macOS and Linux today,
Windows next", and Ultra and Max aren't pushed.

## Builds

- **macOS:** `frontend/macos/scripts/release_macos.sh`: Developer ID, notarized, stapled DMG. Helpers are bundled by the
  `bundle_*.sh` scripts beside it. `keychain-access-groups` needs the Developer ID profile, so it is only in
  `DeveloperID.entitlements`. The app is not sandboxed; no Mac App Store (it would break agents and terminals).
- **Windows:** an MSIX submitted to the Microsoft Store, which signs it.
- **Linux:** `packaging/linux/package.sh` on Ubuntu 22.04: AppImage and .deb with GPG signatures.
- **Unsigned dev builds** for Windows and Linux: push a `builds/*` branch, or run "Dev builds" by hand.
- Secrets are repository secrets, named at the top of `release.yml`.

## In-app updates

`frontend/lib/features/updates/` asks the GitHub releases API at launch. Signed macOS installs use Sparkle with the
release's `appcast.xml`; the AppImage checks `SHA256SUMS.sig` and the hash, then replaces itself; the .deb gets a
download button; Store and dev builds get nothing. One Ed25519 key signs both (`packaging/updates.py`; the public key is
in `Info.plist` and `update_key.dart`). `EVERYAI_UPDATES_API` points the updater at a test endpoint.

## Install scripts and other channels

- `packaging/install/` is `get.everyai.dev` ([README](../../packaging/install/README.md)). Releases need no step there.
- Flathub is off the table (it refuses AI-written manifests and PRs). For COPR the owner allows an `Assisted-by:` line
  as a one-time exception; AUR is pushed by the owner.

## Servers

- The API is `https://api.everyai.dev`: `backend-exp` on a small VM behind a Cloudflare Tunnel. Everything about it,
  including deploying, secrets and moving it, is in [backend-exp/deploy/README.md](../../backend-exp/deploy/README.md).
- The VM is shared with another stack of the owner's (ttt). **Never touch its containers or files.**
- It runs as production: accounts optional, billing off, **no provider keys**. Only the binary is sent there.
- Check the relay after a deploy: `cd frontend && dart run tool/relay_check.dart https://api.everyai.dev`.
- The web app is `https://app.everyai.dev`: `flutter build web --release --wasm` with the launch defines, served as
  Cloudflare static assets. The deploy steps are in the owner's local notes, not in the repo.

## Never verified

The AppImage self-update (unit tests only), `install.ps1` on Windows, and the packaged Linux and Windows apps on most
real machines.
