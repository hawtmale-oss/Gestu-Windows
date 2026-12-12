# Gestu Windows — Release Runbook

How to cut a Gestu (Rust/GPUI) Windows release: bump the version, build the
per-user MSI, optionally code-sign it, publish it to GitHub Releases, and
verify it before announcing. Signing is **one secret away**: until a
certificate is configured the same pipeline produces an unsigned MSI and
everything below still works, just with a SmartScreen warning (see
[Signing](#signing-users-certificate)).

- Repository: `hawtmale-oss/Gestu-Windows`
- Installer: `dist\Gestu-<version>.msi` (WiX v3, per-user, see `wix\Product.wxs`)
- CI: `.github/workflows/ci.yml` — the `release` job runs **only on tags
  `v*`** and uploads the MSI + its SHA256 as a workflow artifact. It does not
  create the GitHub Release for you; publishing is step 5 below.
- In-app updater: polls
  `https://api.github.com/repos/hawtmale-oss/Gestu-Windows/releases/latest`,
  picks the first release asset whose name ends in `.msi` (case-insensitive),
  and — when the asset carries a `sha256:` digest — verifies the download
  against it before handing it to the installer.

---

## Project memory and pairing checks

The development branch adds [project memory review and Relay job updates](MOBILE-PAIRING.md#review-project-memory-on-windows). The C++ Project Manager host is a separate development tool. The standard Windows app builds without the `project-lab` feature. Keep the separate-profile Desktop Lab executable out of the standard installer.

On December 12, 2026, the Windows app suite passed 233 tests. The persistent peer test was skipped because it requires a disposable host and profile. Automated coverage includes memory replacement, storage limits and job changes. Before release, test an upgrade with a disposable existing profile, compare a published fact, confirm that saving requires review, clear the project cache and check that saved memories remain. Pair with a phone on Relay and check both a changed job and manual refresh.

## 1. Version truth

There is exactly **one version number** for a release:

| Source | Value |
|---|---|
| `Cargo.toml` → `[workspace.package] version` (currently `2.8.2`) | **the** version |
| Every crate (`gestu-app`, `gestu-win`, …) | `version.workspace = true` — inherits the above |
| MSI version / filename `Gestu-<version>.msi` | parsed from `Cargo.toml` by `scripts/build-msi.ps1` |
| Git tag | `v<version>`, e.g. `v2.8.2` |
| GitHub Release name/tag | `v<version>`, e.g. `v2.8.2` |
| In-app updater comparison | release `tag_name` vs the running app's version (from the same Cargo version) |

This repo has **no CHANGELOG file** — do not invent one in another repo.
Release notes live in the GitHub Release body (step 5).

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
# 1. Build the release binaries (produces target\release\gestu.exe)
cargo build --release -p gestu-app --bins

# 2. Stage the exe where the packaging script expects it (dist\Gestu.exe).
#    The script throws "Release binary not found" without this copy.
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\gestu.exe dist\Gestu.exe -Force

# 3. Package the MSI (defaults: version from Cargo.toml, output dist\)
pwsh -File scripts/build-msi.ps1 -IncludeLlama:$false
# -> dist\Gestu-<version>.msi
```

Notes:

- Both binaries go into the MSI (`wix\Product.wxs` packages `Gestu.exe` +
  `gestu-cli.exe` + `gestu.ico`). Stage both in `dist\` first (CI does).
- Useful script parameters: `-Version` (override, defaults to the Cargo
  workspace version), `-BinaryPath` (defaults to `dist\Gestu.exe`),
  `-CliPath` (defaults to `dist\gestu-cli.exe`),
  `-OutputDir` (defaults to `dist\`), `-CompressionLevel`
  (`none|low|medium|high|mszip`, default `mszip`).

### The llama.cpp runtime caveat

By default the script tries to bundle a local llama.cpp runtime
(`llama-server.exe` + DLLs) under `<install folder>\llama`. It resolves the
runtime directory as:

1. `-LlamaDir <path>` parameter, else
2. `$env:GESTU_LLAMA_RUNTIME_DIR` if it exists, else
3. the hard-coded fallback `C:\Users\BIG_R\Desktop\Bonsai Desktop\llama`.

That fallback only exists on the original author's machine. Everywhere else
(including CI) the script warns *“llama-server.exe was not found … Building
without llama runtime”* and produces the lightweight app-only MSI. That is
graceful by design, but it means **the published MSI does not bundle llama**
unless you:

- locally: point `-LlamaDir` (or `GESTU_LLAMA_RUNTIME_DIR`) at a real
  llama.cpp build directory, or
- skip bundling **explicitly** with `-IncludeLlama:$false` (what CI does),
  so the choice is deliberate rather than accidental.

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

How the job uses them (each step guarded by
`if: secrets.WIN_CERTIFICATE_BASE64 != ''`, so **absent secrets ⇒ unsigned
build, green pipeline, no failure**):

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

## 4. SHA256 (what the in-app updater verifies)

The updater reads the GitHub API's per-asset `digest` field
(`sha256:<hex>`) and verifies the downloaded MSI against it
before launching it. A release whose asset has no digest cannot be
installed from the app: the download is refused before any network
work with a plain-language error. You never type the digest anywhere:

- **GitHub auto-populates `digest`** when an asset is uploaded to a Release
  (web UI, `gh release upload`, or API) — it is computed from the uploaded
  bytes server-side.
- **Cross-check it anyway** against a locally computed hash of the exact
  file you uploaded. CI already computes one (step “Compute MSI SHA256” in
  the `release` job writes `Gestu-<version>.msi.sha256` next to the artifact
  and into the job summary); locally:

  ```powershell
  (Get-FileHash dist\Gestu-2.9.0.msi -Algorithm SHA256).Hash.ToLowerInvariant()
  ```

  Compare with the release asset's digest:

  ```powershell
  gh api repos/hawtmale-oss/Gestu-Windows/releases/tags/v2.9.0 `
    --jq '.assets[] | select(.name | endswith(".msi")) | .digest'
  # expected output: sha256:<the same 64 hex chars>
  ```

- If the digests differ, the uploaded file is not the file you hashed —
  re-upload and re-check before announcing. (If a release somehow has no
  digest, the updater still downloads the MSI but skips verification;
  publishing through the normal Release flow always produces one.)

---

## 5. Publish the GitHub Release

CI builds and uploads a **workflow artifact** only. Publishing is manual on
purpose — it is the point of no return for the in-app updater.

1. On the `v<version>` tag run in **Actions**, download the
   `Gestu-v<version>-msi` artifact (MSI + `.sha256` file).
2. Create the release in **`hawtmale-oss/Gestu-Windows`**:

   - Tag: `v<version>` (must already exist from step 1).
   - Title: `v<version>` (e.g. `v2.9.0`).
   - Body: short user-facing notes (what changed, known issues).
   - Attach **exactly one** MSI asset — `Gestu-<version>.msi`, as produced
     by the script. The updater takes the first asset ending in `.msi`, so a
     stray second `.msi` (e.g. a debug build) can hijack the update. Do not
     attach the `.sha256` sidecar to the release; it is for your own
     cross-check in step 4.
   - Or from the CLI:

     ```powershell
     gh release create v2.9.0 dist\Gestu-2.9.0.msi `
       --repo hawtmale-oss/Gestu-Windows --title "v2.9.0" --notes "..."
     ```

3. **Prerelease marking:**
   - Mark the release **Prerelease** for test builds (betas, RCs).
     GitHub's `releases/latest` endpoint — which the in-app updater polls —
     **ignores prereleases and drafts**, so a prerelease will not be offered
     to users. Perfect for testing the smoke checklist (step 6) with a
     manually downloaded MSI.
   - For a real release, leave Prerelease **unchecked**; only then does
     `releases/latest` return it and the updater start offering it.
4. Confirm the asset `digest` via the step-4 cross-check, then announce.

---

## 6. Smoke checklist (before announcing)

Run this on a **fresh Windows VM** (clean snapshot, no dev toolchain, no
prior Gestu install) with the exact MSI you are about to publish:

- [ ] Install the MSI per-user; Start Menu + Desktop shortcuts appear;
      Add/Remove Programs shows “Gestu” at the right version.
- [ ] **First-run onboarding** completes (provider/API setup) with no errors.
- [ ] **Create a project** successfully.
- [ ] **Run a job** end-to-end (a quick prompt through a configured provider,
      or the built-in model if bundled) and see it finish without crashing.
- [ ] **Review** the job's output/changes in-app.
- [ ] **Push / open a PR** from the app against a throwaway repo/branch.
- [ ] Close and relaunch from the shortcut; project data persists.
- [ ] **Updater check:** with this build installed, confirm the in-app
      update check against `hawtmale-oss/Gestu-Windows` behaves — if this
      release is already published as “latest”, it should offer the new
      version (or correctly report “up to date” when you are on it); use a
      previous-version install to test the actual upgrade path.
- [ ] If the MSI is signed: `signtool verify /pa /v` passes and the installer
      shows the publisher name. If unsigned: note the SmartScreen prompt —
      expected, not a failure.
- [ ] SHA256 of the downloaded-from-GitHub MSI matches step 4's digest.

Only after every box passes: flip the release out of Prerelease (or publish
it non-prerelease) and announce.

---

## 7. Rollback

The in-app updater only moves **forward** (it offers a newer version than
the installed one); there is no downgrade path. Rollback therefore means
stopping the bleeding, not uninstalling anyone:

1. **Yank the bad release on GitHub.** Edit the release → delete it, or mark
   it **Prerelease**/**Draft**. It immediately disappears from
   `releases/latest`, so no new user is offered it. Users who already
   installed it keep that build — yank­ing does not touch their machines.
2. **Ship a fixed version with a higher number** (e.g. bad `v2.9.0` →
   publish `v2.9.1`). Because the updater only moves forward, existing users
   on the bad build will be offered `v2.9.1` on their next update check.
   Never re-upload different bytes under the same tag/version.
3. If the bad MSI was signed with a compromised certificate, revoke that
   certificate with the CA and rotate the CI secrets (step 3) before the
   next release.

---

## Appendix: blockers & caveats found in `scripts/build-msi.ps1`

Recorded while writing this runbook (script is packaging-only and was not
modified for this doc). Line refs are to the script as of this writing:

- **It does not build the binary it packages** (L53–54, L77–79): defaults to
  `dist\Gestu.exe` and throws if missing, while `cargo build` emits
  `target\release\gestu.exe`. CI/local runs must stage the copy (steps 2/3
  above do this).
- **Hard-coded llama fallback path** (L19, L121–122):
  `C:\Users\BIG_R\Desktop\Bonsai Desktop\llama` exists only on one machine.
  Mitigated by `-LlamaDir` / `$env:GESTU_LLAMA_RUNTIME_DIR` / `-IncludeLlama:$false`;
  when absent it warns (L131) and ships the lightweight MSI — remember the
  published installer is app-only unless you stage a runtime explicitly.
- **WiX discovery is path-list based** (L85–106): only `$env:WIX`, the v3.14 /
  v3.11 install folders, or `candle.exe` on `PATH`; otherwise it throws
  (L105). CI installs WiX via Chocolatey when missing.
- **`heat.exe` is assumed, not checked** (L111, L197–198): discovery verifies
  only `candle.exe`/`light.exe` (L95), so a partial WiX install fails later
  with a less clear error when llama bundling runs `heat.exe`.
- **MSVC DLL staging is silent on failure** (L171–177): if
  `C:\Windows\System32\vcruntime140*.dll` / `msvcp140.dll` are missing, the
  copy is skipped without warning and `llama-server.exe` may fail to start
  on a clean machine.
- **Llama staging is flat** (L163–168): only top-level files of the llama
  directory are copied (no recursion); `.pdb/.lib/.exp/.ilk` excluded
  (L162). A runtime that keeps models/DLLs in subfolders would be silently
  incomplete.
- **`[switch]$IncludeLlama = $true`** (L36): a switch's default is normally
  `$false`; here `$true` is set explicitly. `-IncludeLlama:$false` works,
  but omitting the parameter means “try to bundle”, which is what makes the
  hard-coded fallback above matter.
- **CLI binary packaged (fixed):** `gestu-cli.exe` now rides in the MSI
  (`GestuCliExe` file in `Product.wxs`, `-CliPath` in the script, staged +
  signed in CI). The script throws if `dist\gestu-cli.exe` is missing.
- **No signing/hashing in the script:** it prints only path/size (L239–244).
  Signing and SHA256 happen in CI / step 3–4 of this runbook, never inside
  the packaging script.
- **Scratch dir is wiped unconditionally** (L140–142): `target\wix` is
  deleted and recreated each run. Fine (gitignored scratch), but don't keep
  anything precious there.
