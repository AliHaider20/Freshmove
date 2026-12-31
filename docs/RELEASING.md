# Releasing FreshMove

## 1. Release on GitHub

1. Bump `version` in `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml` and `package.json`, then commit.
2. Tag and push:
   ```
   git tag v0.1.0
   git push origin v0.1.0
   ```
3. The **Release** workflow builds the setup `.exe`, `.msi`, portable `.exe` and `SHA256SUMS.txt`
   and opens a **draft** release. Check it, then click **Publish release**.

## 2. Publish to winget (`winget install FreshMove`)

Needs a published release (step 1). Do this once; later versions are a one-line update.

1. Install Microsoft's helper: `winget install wingetcreate`
2. Create a GitHub token (Settings → Developer settings → Personal access tokens → classic, scope
   `public_repo`). wingetcreate uses it to open the pull request from your account.
3. Generate and submit the manifest:
   ```
   wingetcreate new https://github.com/AliHaider20/Freshmove/releases/download/v0.1.0/FreshMove_0.1.0_x64-setup.exe
   ```
   Answer the prompts: identifier `AliHaider20.FreshMove`, publisher `AliHaider20`, name `FreshMove`,
   license `Apache-2.0`, short description from the README. Choose **submit** at the end.
4. Microsoft's bot validates the PR (it installs the app in a VM); a moderator merges it, usually
   within a few days.

Later versions:
```
wingetcreate update AliHaider20.FreshMove --version 0.2.0 --urls <new setup.exe URL> --submit
```

Unsigned installers are accepted, but SmartScreen may still warn users (see below).

## 3. Code signing (removes "Windows protected your PC")

Free for open-source projects through the **SignPath Foundation**:

1. Apply at <https://signpath.org> (requires: public repo, OSI license ✔ Apache-2.0, release
   builds from CI ✔ `release.yml`). Approval takes days to weeks.
2. Once approved, SignPath gives you an organization id, project slug and an API token.
   Add the token as a repo secret (`SIGNPATH_API_TOKEN`).
3. In `release.yml`, after the build step, upload the unsigned files with the
   `signpath/github-action-submit-signing-request` action and use the signed files it returns for the
   release. SignPath's onboarding gives the exact snippet for your project.

Until then, users click **More info → Run anyway**. SmartScreen warnings also fade on their own as
more people download the same signed-or-not file ("reputation").
