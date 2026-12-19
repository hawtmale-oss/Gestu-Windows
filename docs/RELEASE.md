# Gestu Windows — Release Runbook

For 3.0, complete the [desktop and voice checks](DESKTOP-3.0.md)
before publishing. The desktop package can install the speech models
from Settings. Keep local preview models separate from the MSI.

How to cut a Gestu (Rust/GPUI) Windows release: bump the version, build the
per-user MSI, optionally code-sign it, publish it to the website, and
verify it before announcing. Signing is **one secret away**: until a
certificate is configured the same pipeline produces an unsigned MSI and
everything below still works, just with a SmartScreen warning (see
[Signing](#signing-users-certificate)).

- Repository: `hawtmale-oss/Gestu-Windows`
- Installer: `dist\Gestu-<version>.msi` (WiX v3, per-user, see `wix\Product.wxs`)
- CI: `.github/workflows/ci.yml` — the `release` job runs **only on tags
  `v*`** and uploads the MSI + its SHA256 as a workflow artifact. It does not
  create the GitHub Release for you; publishing is step 5 below.
- Starting with 3.2.1, the app checks the [Windows manifest](https://dl.gestu.ca/windows-latest.json) on Cloudflare R2. The website and the Windows updater use the same release. A GitHub Release is optional.
- Versions through 3.2.0 check GitHub. Users of those versions can install the new MSI from the website to move to the new update channel.
## Project memory and pairing checks

The development branch adds [project memory review and Relay job updates](MOBILE-PAIRING.md#review-project-memory-on-windows). The C++ Project Manager host is a separate development tool. The standard Windows app builds without the `project-lab` feature. Keep the separate-profile Desktop Lab executable out of the standard installer.

On December 12, 2026, the Windows app suite passed 233 tests. The persistent peer test was skipped because it requires a disposable host and profile. Automated coverage includes memory replacement, storage limits and job changes. Before release, test an upgrade with a disposable existing profile, compare a published fact, confirm that saving requires review, clear the project cache and check that saved memories remain. Pair with a phone on Relay and check both a changed job and manual refresh.

## 1. Version truth

There is exactly **one version number** for a release:

| Source | Value |
|---|---|
| `Cargo.toml` → `[workspace.package] version` | Current release version |
| Every crate (`gestu-app`, `gestu-win`, …) | `version.workspace = true` — inherits the above |
| MSI version / filename `Gestu-<version>.msi` | parsed from `Cargo.toml` by `scripts/build-msi.ps1` |
| Git tag | `v<version>`, e.g. `v2.8.2` |
| GitHub Release name/tag | `v<version>`, e.g. `v2.8.2` |
| In-app updater comparison | R2 manifest versionName vs the running app's version (from the same Cargo version) |

Release notes live in the Windows manifest and the gestu.ca changelog.
Set CARGO_HOME to a writable directory outside the user profile if the
default release cache at the drive root is unavailable. Native libraries
can embed absolute source filenames even with Rust path remapping.

### Bump ceremony

1. Edit **only** `Cargo.toml`:

   ```toml
   [workspace.package]
   version = "2.9.0"   # <-- new version, plain MAJOR.MINOR.PATCH
   ```

2. Commit that change on `main` and let CI go green.
3. Tag the commit with the matching version and push the tag:

   ```powershell
   git tag v2.9.0
   git push origin v2.9.0
   ```

4. The `release` job fires on the tag and **fails fast if tag ≠ Cargo
   version** — that check exists so a mismatched tag can never produce a
   mislabeled MSI. If it fails, fix `Cargo.toml`, commit, move the tag
   (`git tag -d v2.9.0`, re-tag the new commit), and push again.

Rules:

- The version must be numeric `MAJOR.MINOR.PATCH` — the MSI builder rejects
  anything else (no `-beta`, no `v` prefix inside `Cargo.toml`).
- Never re-tag an existing version number with different code; bump again.

---

## 2. Build the MSI locally

`scripts/build-msi.ps1` **packages** an MSI; it does **not** compile Gestu.
You build the exe first, stage it, then run the script.

### Prerequisites

- Rust toolchain pinned by `rust-toolchain.toml` (`rustup toolchain install`
  at the repo root picks channel `1.100.1` with `rustfmt` + `clippy`).
- **WiX Toolset v3.14** (or 3.11). The script looks, in order, for
  `$env:WIX\bin`, `C:\Program Files (x86)\WiX Toolset v3.14\bin`,
  `C:\Program Files (x86)\WiX Toolset v3.11\bin`,
  `C:\Program Files\WiX Toolset v3.14\bin`, then `candle.exe` on `PATH`.
  Install from https://wixtoolset.org/releases/ (v3.x line — **not** WiX v4,
  whose binaries/CLI are incompatible with this script) or set `$env:WIX`.
- PowerShell 7 (`pwsh`) recommended; Windows PowerShell 5.1 also works.

### Steps

```powershell
# Use the regular Windows profile for the MSI.
& .\scripts\prepare-sherpa.ps1
. .\scripts\release-paths.ps1
cargo build --locked --release -p gestu-app --bins
if ($LASTEXITCODE) { throw "Build failed" }

$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "target" }
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item "$target\release\gestu.exe" dist\Gestu.exe -Force
Copy-Item "$target\release\gestu-cli.exe" dist\gestu-cli.exe -Force
$runner = & .\scripts\stage-llama-cpu.ps1
& .\scripts\build-msi.ps1 -LlamaDir $runner
```

Notes:

- Both binaries go into the MSI (`wix\Product.wxs` packages `Gestu.exe` +
  `gestu-cli.exe` + `gestu.ico`). Stage both in `dist\` first (CI does).
- Useful script parameters: `-Version` (override, defaults to the Cargo
  workspace version), `-BinaryPath` (defaults to `dist\Gestu.exe`),
  `-CliPath` (defaults to `dist\gestu-cli.exe`),
  `-OutputDir` (defaults to `dist\`), `-CompressionLevel`
  (`none|low|medium|high|mszip`, default `mszip`).

### The local inference engine

The Windows 3.0 build and release workflow use the pinned x64 CPU build of
[llama.cpp b11556](https://github.com/ggml-org/llama.cpp/releases/tag/b11556).
The staging script checks the archive and license hashes, includes the
server and its runtime libraries, and adds a marker for the RAM-only fit
check. No local model weights, profile data or speech models go in the MSI.
Test the packaged runner with `llama-server.exe --version` after extraction.

A custom runtime can be supplied with `-LlamaDir` or
`GESTU_LLAMA_RUNTIME_DIR`. Pass `-IncludeLlama:$false` for app-only builds.

When bundling, only files directly inside the llama directory are staged
(subfolders are not); `.pdb/.lib/.exp/.ilk` are excluded, and app-local
MSVC runtime DLLs (`vcruntime140.dll`, `vcruntime140_1.dll`, `msvcp140.dll`)
are copied from `C:\Windows\System32` when present.

---

## 3. Signing (user's certificate)

No certificate ships with this repo or environment. Signing is wired so that
all it takes is supplying one certificate; CI and local commands are below.

### What gets signed, and in what order

1. `Gestu.exe` — **before** packaging, so the signed binary is the one inside
   the MSI.
2. `Gestu-<version>.msi` — after packaging. Signing the MSI alone does not
   sign the exe inside it, hence both.

Use SHA-256 digests and a countersignature timestamp
(`http://timestamp.digicert.com`) so signatures stay valid after the
certificate expires.

### Locally

```powershell
# Sign the exe (before running build-msi.ps1), from the repo root:
signtool sign /fd SHA256 /sha1 <CERT_THUMBPRINT> `
  /tr http://timestamp.digicert.com /td SHA256 dist\Gestu.exe

# ...build the MSI (step 2)...

# Sign the MSI:
signtool sign /fd SHA256 /sha1 <CERT_THUMBPRINT> `
  /tr http://timestamp.digicert.com /td SHA256 dist\Gestu-<version>.msi

# Verify:
signtool verify /pa /v dist\Gestu-<version>.msi
```

(`signtool.exe` ships with the Windows SDK; if it is not on `PATH`, use
`C:\Program Files (x86)\Windows Kits\10\bin\<version>\x64\signtool.exe`.)

### In CI (one secret away)

Configure two repository secrets — **Settings → Secrets and variables →
Actions** — and the `release` job signs automatically:

| Secret | Value |
|---|---|
| `WIN_CERTIFICATE_BASE64` | The `.pfx` (PKCS#12) code-signing certificate, base64-encoded so it fits in a secret. Produce it with: `[Convert]::ToBase64String([IO.File]::ReadAllBytes("cert.pfx"))` |
| `WIN_CERTIFICATE_PASSWORD` | The password protecting that `.pfx` |

How the job uses them (the `import-cert` step checks
`WIN_CERTIFICATE_BASE64` in step `env:` and sets `outputs.enabled`, so
**absent secrets ⇒ unsigned build, green pipeline, no failure**):

1. Decodes the base64 to `%RUNNER_TEMP%\gestu-signing.pfx` and imports it
   into `Cert:\CurrentUser\My` via `Import-PfxCertificate`, publishing the
   thumbprint as `SIGN_THUMBPRINT` (and resolving `signtool.exe` to
   `SIGNTOOL_PATH`) through `$GITHUB_ENV`.
2. Signs `dist\Gestu.exe` before packaging.
3. Signs the produced MSI after packaging.
4. Removes the imported certificate and deletes the temp `.pfx`
   (`if: always()` cleanup step).

**Never commit a `.pfx` to the repo**, and rotate the certificate without
touching any code — replacing the two secrets is the whole change.

### SmartScreen expectation

Until a certificate (especially an EV/OV cert with reputation) has signed
enough downloads over time, Windows SmartScreen will still show *“Windows
protected your PC”* for the MSI. Signing gives users a verifiable publisher
and a trusted install prompt; it does not instantly remove the warning.
Expect the warning on day one and plan the announcement copy accordingly
(“More info → Run anyway”) for early releases.

---

## 4. Check the release files

Build from a clean checkout with the path remapping script above. Check both executables and the extracted MSI for developer paths. Do not bundle personal models, profiles, logs or settings. Verify the hash after any signing step and test the MSI on a separate profile.

## 5. Publish Windows downloads

Use the gestu-downloads R2 bucket. Keep the existing manifest and stable MSI for rollback. Upload the versioned MSI and a matching .sha256 text file first. Download them through dl.gestu.ca and compare the digest and length with the local MSI. Update the website changelog and both guides. Preserve Android metadata and check the site before deploying.

Update gestu-windows-latest.msi and then windows-latest.json. The manifest needs versionName (major.minor.patch), sizeBytes, sha256, versionedMsiUrl, msiUrl, notesUrl and releasedAt. Use the exact versioned URL https://dl.gestu.ca/Gestu-VERSION.msi and the notes anchor https://gestu.ca/changelog/#vVERSION-win. An optional releaseNotes string appears inside the app. Keep the manifest fresh with cache revalidation.

## 6. Verify the live release

Check both download URLs and the published digest. In a previous build using the R2 channel, verify the update badge, release notes and installer. Check that the same version produces no update. The opt-in automatic check and manual check both respect Total Privacy. Missing or invalid hashes block installation.

## 7. Rollback

If a release must be pulled, restore the previous stable installer, manifest and website together. Already upgraded clients need a higher patch version containing the fix. Preserve the valid versioned files so that a download already offered by the updater still matches its digest.
## Appendix: blockers & caveats found in `scripts/build-msi.ps1`

Recorded while writing this runbook (script is packaging-only and was not
modified for this doc). Line refs are to the script as of this writing:

- **It does not build the binary it packages** (L53–54, L77–79): defaults to
  `dist\Gestu.exe` and throws if missing, while `cargo build` emits
  `target\release\gestu.exe`. CI/local runs must stage the copy (steps 2/3
  above do this).
- Supply the verified runtime path explicitly. Confirm the MSI shows
  `Llama: True` before distributing the local AI build.
- **WiX discovery is path-list based** (L85–106): only `$env:WIX`, the v3.14 /
  v3.11 install folders, or `candle.exe` on `PATH`; otherwise it throws
  (L105). CI installs WiX via Chocolatey when missing.
- WiX must provide `heat.exe` to harvest runtime files.
- **MSVC DLL staging is silent on failure** (L171–177): if
  `C:\Windows\System32\vcruntime140*.dll` / `msvcp140.dll` are missing, the
  copy is skipped without warning and `llama-server.exe` may fail to start
  on a clean machine.
- **Llama staging is flat** (L163–168): only top-level files of the llama
  directory are copied (no recursion); `.pdb/.lib/.exp/.ilk` excluded
  (L162). A runtime that keeps models/DLLs in subfolders would be silently
  incomplete.
- The packaging script allows an app-only build if the runner is absent.
  The release workflow explicitly stages the CPU runner.
- **CLI binary packaged (fixed):** `gestu-cli.exe` now rides in the MSI
  (`GestuCliExe` file in `Product.wxs`, `-CliPath` in the script, staged +
  signed in CI). The script throws if `dist\gestu-cli.exe` is missing.
- **No signing/hashing in the script:** it prints only path/size (L239–244).
  Signing and SHA256 happen in CI / step 3–4 of this runbook, never inside
  the packaging script.
- WiX intermediates are isolated in a unique subdirectory under
  `$CARGO_TARGET_DIR\wix`, defaulting to `target\wix`.
