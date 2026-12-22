# Gestu Windows — Release Runbook

For 3.0, complete the [desktop and voice checks](DESKTOP-3.0.md)
before publishing. The desktop package can install the speech models
from Settings. Keep local preview models separate from the MSI.

How to cut a Gestu (Rust/GPUI) Windows release: bump the version, build the
per-user MSI, optionally code-sign it, publish it to the website, and
verify it before announcing. Signing is **one secret away**: until a
certificate is configured the same pipeline produces an unsigned MSI and
everything below still works, just with a SmartScreen warning (see
[Signing](#3-signing-microsoft-artifact-signing)).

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

## 3. Signing (Microsoft Artifact Signing)

No certificate or credentials ship with this repo. Release signing uses
**Microsoft Artifact Signing** (formerly Azure Trusted Signing) so private keys
never live in exportable `.pfx` files or on developer machines.

> **Important Azure subscription requirement:** Microsoft Artifact Signing does
> **not** support free, trial, or **sponsored** Azure subscriptions (including
> Microsoft for Startups / Azure Sponsorship credits). Add a separate
> **Pay-As-You-Go** subscription in the same Azure tenant solely for the
> Artifact Signing resource (Basic tier is $9.99/month for up to 5,000
> signatures/month).

### One-time Azure setup

1. In the Azure Portal, switch to a **paid Pay-As-You-Go subscription** and
   create an **Artifact Signing** account (Basic tier, e.g. `East US`).
2. Under **Identity validations**, create a **Public** organization validation
   using your registered legal company name, registered address, and `gestu.ca`
   domain email.
3. Once validation is approved, create a **Public Trust** **Certificate Profile**.
4. Under **Access control (IAM)** on the Artifact Signing account:
   - Assign your developer user the **`Artifact Signing Certificate Profile Signer`**
     role (for local signing via `az login`).
   - For GitHub Actions, create an Entra **App Registration** with a
     **Federated Credential** targeting `hawtmale-oss/Gestu-Windows` (tag/branch
     subject) and assign that service principal the same
     **`Artifact Signing Certificate Profile Signer`** role.

### What gets signed, and in what order

1. `dist\Gestu.exe` and `dist\gestu-cli.exe` — **before** running
   `scripts/build-msi.ps1`, so the signed binaries are what land inside the MSI.
2. `dist\Gestu-<version>.msi` — **after** packaging. Signing the MSI alone does
   not sign the executables inside it.
3. Recompute the MSI `SHA256` **after** signing and update `dl.gestu.ca`
   (`Gestu-<version>.msi`, `gestu-windows-latest.msi`, `windows-latest.json`).

All signatures use SHA-256 digests and an RFC 3161 timestamp
(`http://timestamp.acs.microsoft.com`) so signatures remain valid after the
short-lived leaf certificate expires.

### Locally (`scripts/sign-release.ps1`)

Prerequisites on the signing workstation:
- Windows 10/11 SDK (`signtool.exe` x64)
- Azure CLI (`winget install Microsoft.AzureCLI`) signed in via `az login`
- .NET 10 Runtime x64 (`winget install Microsoft.DotNet.Runtime.10`) for `Microsoft.ArtifactSigning.Client`

Sign in with Azure CLI (`az login` — make sure you target the tenant holding
your Artifact Signing account) and set the three environment variables once per
shell (or pass `-Endpoint`, `-AccountName`, `-CertificateProfileName`):

```powershell
$env:AZURE_SIGNING_ENDPOINT     = "https://eus.codesigning.azure.net/"
$env:AZURE_SIGNING_ACCOUNT      = "<your-artifact-signing-account>"
$env:AZURE_SIGNING_CERT_PROFILE = "<your-public-trust-cert-profile>"

# 1. Sign both staged executables BEFORE building the MSI:
.\scripts\sign-release.ps1 -Files dist\Gestu.exe, dist\gestu-cli.exe

# 2. Build the MSI (step 2 above)...

# 3. Sign the produced MSI:
.\scripts\sign-release.ps1 -Files dist\Gestu-<version>.msi

# 4. Verify MSI metadata/payloads and Authenticode signatures:
.\scripts\build-msi.ps1 -VerifyMsi dist\Gestu-<version>.msi
.\scripts\sign-release.ps1 -VerifyOnly -Files dist\Gestu.exe, dist\gestu-cli.exe, dist\Gestu-<version>.msi
```

`scripts/sign-release.ps1` automatically locates x64 `signtool.exe` from the
Windows SDK and downloads/caches `Microsoft.ArtifactSigning.Client`
(`Azure.CodeSigning.Dlib.dll`) under `%LOCALAPPDATA%\Gestu\artifact-signing-client`.

### In CI (GitHub Actions OIDC)

Configure these repository secrets/variables under **Settings → Secrets and
variables → Actions** and the `release` job signs automatically on `v*` tags:

| Name | Where | Value |
|---|---|---|
| `AZURE_CLIENT_ID` | Secret | Entra App Registration client ID |
| `AZURE_TENANT_ID` | Secret | Entra tenant ID |
| `AZURE_SUBSCRIPTION_ID` | Secret | Paid Pay-As-You-Go Azure subscription ID |
| `AZURE_SIGNING_ENDPOINT` | Secret or Variable | Regional endpoint, e.g. `https://eus.codesigning.azure.net/` |
| `AZURE_SIGNING_ACCOUNT` | Secret or Variable | Artifact Signing account name |
| `AZURE_SIGNING_CERT_PROFILE` | Secret or Variable | Public Trust certificate profile name |

Behavior:
- **None configured** ⇒ unsigned build, green pipeline, no failure.
- **Partially configured** ⇒ fails fast so a misconfiguration never ships an
  unsigned release silently.
- **All configured** ⇒ logs in via OIDC (`azure/login@v2`), signs `Gestu.exe`
  and `gestu-cli.exe` via `azure/artifact-signing-action@v2`, builds the MSI,
  signs the MSI, verifies all three Authenticode signatures, runs
  `build-msi.ps1 -VerifyMsi`, and hashes the signed MSI.

### SmartScreen expectation

Signing immediately replaces **"Unknown publisher"** with your verified company
name. Because Windows SmartScreen evaluates reputation per publisher/file over
time, early downloads of a brand-new signing identity may still show an initial
prompt until reputation builds. Submit each new signed MSI to the
[Microsoft Security Intelligence portal](https://www.microsoft.com/en-us/wdsi/filesubmission)
(**Software developer** option) right after signing to accelerate clearance.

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
