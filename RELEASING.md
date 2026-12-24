# Releasing

## Windows

A tag starts a release. GitHub runs the tests, builds the program, and
publishes it with its notes (`.github/workflows/release-windows.yml`).

1. Set the new version in `Cargo.toml` and run `cargo check`, which writes it
   to `Cargo.lock`.
2. In `CHANGELOG.md`, rename `## Unreleased` to the version, such as
   `## 0.2.0`. That section becomes the release's notes.
3. Commit, push to `master`, and wait for CI to pass.
4. Tag that commit and push the tag:

   ```
   git tag v0.2.0
   git push origin v0.2.0
   ```

The build stops early if the tag, `Cargo.toml` and `CHANGELOG.md` disagree, and
nothing is published unless every test passes. The release holds
`PeakMail-Setup.exe`, `peakmail-windows-x86_64.zip` with the same program in it,
their checksums, and `latest.json`. Installed copies
read that last one and update themselves from it, so **a published release is
what every copy will download and run**. Since the program is not signed, what
stands behind an update is GitHub's own TLS and the checksum in that file. The names never
change, so this is always the newest one:

```
https://github.com/FablePeak/peakmail/releases/latest/download/PeakMail-Setup.exe
```

To try a build without publishing it, run **Release for Windows** by hand on the
Actions page and take the zip from the run.

Three things are optional:

- **Google sign-in.** It works in downloads only if the repository has the
  secrets `PEAKMAIL_GOOGLE_CLIENT_ID` and `PEAKMAIL_GOOGLE_CLIENT_SECRET`.
  Without them people use an app password.
- **Microsoft sign-in.** The same, with the secret
  `PEAKMAIL_MICROSOFT_CLIENT_ID`. Without it people need an application ID of
  their own; docs/accounts.md says how to register an app.
- **Signing.** The program is not signed, so Windows warns the first time it is
  started. That needs a code signing certificate.

## macOS and Linux

> The rest of this page is how Spool, the project PeakMail is based on, made its
> macOS and Linux releases. None of it has been used for PeakMail: there are no
> signing certificates or secrets here, and neither system has been built since
> the interface moved to nsh. `scripts/release.sh` pushes a `v` tag of its own,
> which would now start the Windows release too, so do not use it as it is.

PeakMail is developed and released in this repository: each release here
carries the signed, notarized disk image, and installed copies check this
repository's latest release for updates.

One script cuts the release on a Mac and publishes it. Cutting an official
release needs the signing certificate and the credentials below, none of which
are in this repository; building PeakMail for yourself needs none of them (see
[docs/development.md](docs/development.md#building)).

## Cutting a release

```sh
scripts/release.sh
```

It asks whether this is a patch, minor or major release, shows the notes and
what it is about to do, and on a yes:

1. sets the version in `Cargo.toml`, `Cargo.lock` and
   `crates/app/bundle/Info.plist`;
2. builds both architectures, `lipo`s them into one binary, signs the bundle
   and the disk image, sends it to Apple for notarization and staples the
   ticket (`scripts/package.sh`, about 10–15 minutes);
3. commits, tags `v<version>` and pushes both;
4. creates the release on `FablePeak/peakmail` with the disk image and, as
   its notes, the `CHANGELOG.md` section for that version if there is one, or
   else the commit subjects since the last tag — the moment installed copies are offered
   it.

The disk image is uploaded twice: as `PeakMail-<version>.dmg`, and as
`PeakMail.dmg`, a name that never changes. GitHub serves the newest release's
assets at a fixed address, so this link is always the latest build:

```
https://github.com/FablePeak/peakmail/releases/latest/download/PeakMail.dmg
```

It builds before it commits, so a failed build or notarization leaves the
version where it was and nothing pushed; fix it and run it again. It refuses to
run off `master`, out of step with `origin`, or with anything but the changelog
uncommitted. A version that was tagged but never published — a publish that
failed half-way — is offered again, to build and publish, while the app has not
changed since the tag.

## Releasing for Linux

`scripts/release.sh` releases Linux too. After the Mac release is published it
pushes a tag named for the version with the next beta number, such as
`linux-v0.1.21-beta.1`, and waits for the build. It only does this when
something Linux builds from has changed since the last Linux tag (`crates`,
`extensions`, `Cargo.*`, `rust-toolchain.toml`, `packaging/linux` or the
workflow). A Linux build that fails leaves the Mac release in place; fix it,
delete the tag, and push it again.

`.github/workflows/release-linux.yml` builds x86_64 and aarch64 on Ubuntu 22.04,
whose glibc sets the oldest system the result runs on, starts the x86_64 one on
four distributions, and publishes it with `packaging/linux/install.sh`. Its
notes are `packaging/linux/RELEASE_NOTES.md` with the `CHANGELOG.md` section for
the version in place of `@CHANGES@`, so one changelog entry serves both.

A Linux beta on its own is still a tag pushed by hand:

```sh
git tag -a linux-v0.1.21-beta.2 -m "PeakMail for Linux 0.1.21 beta 2"
git push origin linux-v0.1.21-beta.2
```

It is always a prerelease, and has to be: Macs update from this repository's
*latest* release and expect a disk image in it. The tags start with `linux-` so
that `scripts/release.sh`, which looks for `v*`, does not count from them.

For Gmail's one-button sign-in, set the `PEAKMAIL_GOOGLE_CLIENT_ID` and
`PEAKMAIL_GOOGLE_CLIENT_SECRET` repository secrets. Without them the build works,
and Gmail accounts need an app password or their own client. For Outlook's, set
`PEAKMAIL_MICROSOFT_CLIENT_ID`.

## What the Mac needs, once

- **The Developer ID certificate** — "Developer ID Application: JOE DESIGNS
  LLC (ULMVR3KWCR)" — in the login keychain, private key and all. The team is
  checked: installed copies refuse an update signed by any other. Only the
  team's Account Holder can make one: Xcode → Settings → Accounts → the team →
  Manage Certificates → + → Developer ID Application.
- **Notarization credentials**, saved in the keychain. Interactive, and asks
  for an app-specific password from
  [appleid.apple.com](https://appleid.apple.com/account/manage):

  ```sh
  xcrun notarytool store-credentials peakmail \
      --apple-id <your-apple-id> --team-id ULMVR3KWCR
  ```

- **The Google OAuth client**, saved in the keychain. The source leaves it
  empty (`crates/net/src/oauth.rs`) and `scripts/package.sh` compiles it in,
  refusing to build a release without it — one that shipped without it could
  not sign in to Gmail. The ID and secret are on the Desktop app client in the
  [Google Cloud console](https://console.cloud.google.com/apis/credentials):

  ```sh
  security add-generic-password -U -s peakmail-release -a google-client-id -w '<client id>'
  security add-generic-password -U -s peakmail-release -a google-client-secret -w '<client secret>'
  ```

  `PEAKMAIL_GOOGLE_CLIENT_ID` and `PEAKMAIL_GOOGLE_CLIENT_SECRET` in the
  environment take precedence over the keychain.

- **Xcode**, for `metal`, `codesign`, `notarytool`, `stapler` and `hdiutil`;
  **rustup**, which fetches the toolchain `rust-toolchain.toml` pins; and
  **gh**, logged in as someone who can write to `FablePeak/peakmail`.

`PEAKMAIL_IDENTITY` and `NOTARY_PROFILE` override the certificate and the profile.

`scripts/package.sh --no-notarize` stops after signing, which is the fast way
to check that a change to the bundle still passes `codesign --verify`.

For everyday work, `scripts/bundle.sh` is unchanged: an ad-hoc signature, the
native architecture only, no Apple involved.

## Releasing from GitHub instead

`.github/workflows/release.yml` does the same build on GitHub's macOS machines,
for when no Mac with the certificate is to hand. It only runs when started by
hand, from the Actions tab: with **publish** off it uploads the disk image as a
workflow artifact; with it on it publishes the release here, using the
workflow's own token. Nothing starts it automatically: a release is meant to be
a deliberate act rather than a side effect of a push.

## Entitlements

`scripts/peakmail.entitlements` asks the hardened runtime for one thing:
`com.apple.security.cs.allow-unsigned-executable-memory`.

Extensions are why. A component is WebAssembly, and running one means compiling
it to arm64 at load and jumping into the result — which is exactly what the
hardened runtime exists to stop. Without the entitlement the kernel kills the
process the moment an extension loads, and it does not look like a signing
problem when it happens:

```
Exception Type:      EXC_BAD_ACCESS (SIGKILL (Code Signature Invalid))
Termination Reason:  Namespace CODESIGNING, Code 2, Invalid Page
```

It is `allow-unsigned-executable-memory` rather than the narrower `allow-jit`
because `allow-jit` covers only regions mapped with `MAP_JIT`, and wasmtime's
unix backend uses an ordinary `mmap` made executable with `mprotect`. Apple
accepts the entitlement through notarization; it is a documented exception, not
a workaround.

The cost is real and worth naming: it applies to the whole process, not to the
extension host, and it is the one protection the hardened runtime gives up. The
alternative is wasmtime's Pulley interpreter, which runs WebAssembly without
generating native code — no entitlement, much slower execution.

`scripts/bundle.sh` checks that the signature actually carried the entitlement
and fails if it did not, because an app signed without it builds cleanly,
launches, draws a window, and dies later on somebody else's machine.

## The secrets the GitHub workflow needs

Only for releasing from GitHub; `scripts/release.sh` uses the keychain.

Set these under Settings → Secrets and variables → Actions in **this**
repository.

| Secret | What it is |
|---|---|
| `MACOS_CERTIFICATE_P12` | The Developer ID Application certificate and its private key, exported from Keychain Access as a `.p12`, then `base64 -i cert.p12 \| pbcopy`. |
| `MACOS_CERTIFICATE_PASSWORD` | The password set when exporting that `.p12`. |
| `PEAKMAIL_IDENTITY` | `Developer ID Application: JOE DESIGNS LLC (ULMVR3KWCR)` — the name `codesign` matches against, exactly as `security find-identity -v -p codesigning` prints it. |
| `APPLE_ID` | An Apple ID on the JOE DESIGNS LLC team. |
| `APPLE_APP_PASSWORD` | An app-specific password for that Apple ID. Not the account password; notarization refuses it. |
| `APPLE_TEAM_ID` | `ULMVR3KWCR`. |
| `PEAKMAIL_GOOGLE_CLIENT_ID` | The Google OAuth Desktop app client ID, compiled into the build. |
| `PEAKMAIL_GOOGLE_CLIENT_SECRET` | That client's secret. |

Publishing needs no secret of its own: the release is created in this
repository, which the workflow's `GITHUB_TOKEN` can write to.

The certificate expires; Developer ID certificates last five years and the
workflow will start failing on the day it does, with a signing error that does
not say so. Re-export and replace the two `MACOS_CERTIFICATE_*` secrets.

## How an installed copy updates itself

PeakMail checks this repository for a newer release on launch, and from
**PeakMail → Check for Updates…** on demand. What it finds appears at the foot of
the sidebar; nothing is downloaded, and nothing is replaced, until it is
pressed.

That means a release is not only a download link — it is what every installed
copy will fetch and run. Three things the release already does are what make
that safe, and an update refuses to install if any of them is missing:

- the bundle's signature is intact (`codesign --verify --deep --strict`),
- its leaf certificate is team `ULMVR3KWCR` — a valid Developer ID only proves
  that *somebody* signed it,
- and Apple has notarized it (`spctl --assess`).

The version comes from the tag, compared against `CARGO_PKG_VERSION`. This is
the third place the version number has to be right, after `Cargo.toml` and
`Info.plist`: a release tagged lower than the version it contains is a release
nobody is offered.

Drafts and prereleases are ignored, so the manual workflow run described above
stays invisible to installed copies.

A copy that cannot replace itself — a `cargo run` build, or an app installed
somewhere the user cannot write — says so and offers the release page instead.

## The icon

`crates/app/icons/app-icon.svg` is the artwork; everything else is rendered
from it. After changing it, render it again with any program that draws SVG:

- `app-icon.png`, 1024 × 1024, for the macOS bundle.
- `peakmail.png`, 256 × 256, for Linux.
- `peakmail.ico`, holding 16, 20, 24, 32, 40, 48, 64, 128 and 256 pixels, for
  the Windows executable and its windows. Render each size from the SVG rather
  than shrinking the big one: the small ones stay sharper. A test checks that
  the sizes Windows asks for are there.
