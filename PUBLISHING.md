# Publishing the Open Drive SDKs

Runbook for releasing the three server-side SDKs to their package
registries. Prepared 2026-12-12 (names verified available that day);
**nothing has been published to a registry yet** — the SDK READMEs and
[docs/integration.md](docs/integration.md) describe install-from-repo
as the current truth until the first release of each SDK. The PHP
mirror repository exists and is tagged (see the Packagist section),
but the package has not been submitted to Packagist yet.

| SDK | Registry | Package name | Source | First version |
|---|---|---|---|---|
| Node / TypeScript | npm | `open-drive` | `sdks/node` | 0.1.0 |
| Python | PyPI | `open-drive-sdk` (import `open_drive`) | `sdks/python` | 0.1.0 |
| PHP | Packagist | `aboudeif/open-drive` | `sdks/php` (via mirror repo, see below) | git tag `v0.1.0` |

SDK versions are independent of the server version (0.2.0) and of each
other. The repository copies stay the source of truth; registries only
distribute builds of them.

## Before any publish

1. CI is green on `main`, including the `sdk-node`, `sdk-php` and
   `sdk-python` jobs.
2. The version being published is the one in the package metadata
   (`sdks/node/package.json`, `sdks/python/pyproject.toml` +
   `open_drive/constants.py` `SDK_VERSION`; PHP has no version field —
   the git tag is the version).
3. Credentials are entered through the secure entry flow only — never
   pasted into chat, committed, or put in shell history files. Tokens
   are scoped to publishing the one package where the registry allows
   it.

## npm — `@aaboudeif/open-drive`

Scoped name: npm rejects unscoped `open-drive` as too similar to the
existing `opendrive` package (verified on the first publish attempt,
2026-12-12), so the package publishes under the maintainer's scope
with public access.

**Account needed:** an npm account (npmjs.com) with publish rights;
for automation, a granular access token scoped to the
`@aaboudeif/open-drive` package (or an automation token). 2FA on the
account is strongly recommended; `npm publish` will prompt for the
OTP unless the token bypasses it.

```sh
cd sdks/node
npm ci
npm test
npm pack --dry-run   # inspect the tarball contents one last time
npm publish          # publishConfig.access is already "public"
```

Verify in a clean directory: `npm install @aaboudeif/open-drive`
and run the README quickstart against a test server.

## PyPI — `open-drive-sdk`

Distribution name: PyPI already has an unrelated `opendrive`
project, and separator-insensitive similarity checks would make
`open-drive` collide with it (the same issue npm raised), so the
Python distribution is `open-drive-sdk`. The import package remains
`open_drive`.

**Account needed:** a PyPI account (pypi.org) with 2FA enabled (PyPI
requires it) and an API token. For the first upload the token must be
account-scoped (the project does not exist yet); afterwards, replace
it with a project-scoped token for `open-drive-sdk`.

```sh
cd sdks/python
python3 -m unittest discover          # 19 tests
python3 -m pip install build twine    # once, in a venv
python3 -m build                      # sdist + wheel into dist/
python3 -m twine check dist/*
python3 -m twine upload dist/*        # username __token__, password = API token
```

Verify in a clean venv: `pip install open-drive-sdk` and run the README
quickstart against a test server.

## Packagist — `aboudeif/open-drive`

**Packagist cannot publish `sdks/php` from this monorepo.**
Packagist.org requires `composer.json` at the root of the submitted
git repository (https://packagist.org/about) and explicitly does not
support installing packages from a repository subdirectory
(https://blog.packagist.com/installing-composer-packages-from-monorepos/);
subdirectory "multipackages" exist only on paid Private Packagist,
which would force consumers to add a private repository — wrong for a
public SDK. A consumer-side Composer `path` repository pointing at a
clone's `sdks/php` works today (documented in the SDK README); a
`vcs` repository pointing at this monorepo does not, for the same
root-`composer.json` reason.

**Route taken: a read-only subtree-split mirror repo** (the standard
Symfony/TYPO3-style approach), approved by Abdullah on 2026-12-12.
Done so far:

- Mirror created: https://github.com/aboudeif/open-drive-php-sdk
  (public, Apache-2.0; the package name stays `aboudeif/open-drive`
  regardless of the mirror repo name). It is described as a read-only
  subtree split of this repository, with issues and pull requests
  directed here.
- Initial split of `sdks/php` pushed to the mirror's `main`, with a
  read-only notice prepended to the mirror README (the source README
  in `sdks/php` does not carry it) and the Apache-2.0 `LICENSE` at the
  mirror root next to `composer.json`.
- First release tagged on the mirror: `v0.1.0` (aligns with the other
  SDKs). There is deliberately no corresponding tag in this
  repository for 0.1.0.
- Split workflow added here:
  [`.github/workflows/split-php-sdk.yml`](.github/workflows/split-php-sdk.yml)
  runs [`.github/scripts/split-php-sdk.sh`](.github/scripts/split-php-sdk.sh)
  on pushes to `main` that touch `sdks/php/**` (or the workflow/script
  themselves) and on manual dispatch. It splits `sdks/php`,
  re-adds the mirror README's read-only notice on top of the split
  tree (preserving the exact notice text already on the mirror), and
  force-updates the mirror's `main` — safe because the mirror is
  generated output with no independent history; mirror tags are never
  touched by a main sync. **Until the `MIRROR_TOKEN` secret below
  exists, the workflow skips gracefully**: it emits a `::notice::`
  explaining that the secret is not configured and finishes green
  without pushing, so `sdks/php` pushes do not fail in the meantime.

**Remaining steps (Abdullah):**

1. Create a fine-grained personal access token scoped **only** to
   `aboudeif/open-drive-php-sdk` with repository permission
   **Contents: Read and write** (GitHub → Settings → Developer
   settings → Fine-grained tokens; resource owner `aboudeif`, only
   that one repository selected). Then add it as an Actions secret
   named `MIRROR_TOKEN` in **this** repository: `aboudeif/open-drive`
   → Settings → Secrets and variables → Actions → New repository
   secret. The token value goes only into that secret form — never
   into chat, a commit, or a shell. Optionally, run the "Split PHP
   SDK to Packagist mirror" workflow manually once (Actions tab →
   Run workflow, `release_tag` left empty) and confirm the run syncs
   the mirror instead of printing the skip notice.
2. Create the Packagist account via GitHub login on packagist.org
   (username `aboudeif`, matching the prepared package name), submit
   `https://github.com/aboudeif/open-drive-php-sdk`, and enable the
   GitHub auto-update integration/hook Packagist offers after
   submission, so future mirror tags appear on Packagist
   automatically.
3. After the submission is verified — `composer require
   aboudeif/open-drive` resolves `v0.1.0` in a clean project and the
   README quickstart runs — flip the PHP install instructions in
   `sdks/php/README.md` and `docs/integration.md` to
   `composer require aboudeif/open-drive` (keeping the path-repository
   route as the development alternative), per "After the first
   publish" below.

**Future PHP releases.** The workflow syncs the mirror `main` branch
automatically, but it never creates tags in this repository and does
not invent versions. To release `vX.Y.Z`: land the SDK changes on
`main`, tag this repository `php-sdk-vX.Y.Z` and push the tag
(`git tag php-sdk-vX.Y.Z && git push origin php-sdk-vX.Y.Z`), then
dispatch the split workflow manually with `release_tag` set to
`vX.Y.Z`. The script splits the tagged commit and creates tag
`vX.Y.Z` on the mirror; Packagist picks it up through the auto-update
hook. Mirror tags are create-only — if `vX.Y.Z` already exists on the
mirror with different contents the run fails instead of moving it, so
bump the version rather than re-tagging. A tag dispatch does not move
mirror `main`; it catches up on the next `sdks/php` push or a plain
dispatch with `release_tag` empty.

## Version bumps (later releases)

1. Bump the version in the package metadata (Node:
   `sdks/node/package.json` + lockfile via `npm install
   --package-lock-only`; Python: `sdks/python/pyproject.toml` **and**
   `open_drive/constants.py` `SDK_VERSION`; PHP: no file change, the
   new git tag is the version — tag this repository
   `php-sdk-vX.Y.Z`, then dispatch the split workflow with
   `release_tag=vX.Y.Z` as described in the Packagist section).
2. Note the change in the SDK README if behaviour changed; keep the
   three SDKs' surfaces in sync where the API allows.
3. Re-run that SDK's tests, then the registry command above. npm and
   PyPI versions are immutable once published — never re-publish the
   same version; bump instead. Packagist versions come from tags;
   never move a published tag.

## After the first publish of each SDK

Flip the install instructions from install-from-repo to the registry
command, keeping the repo route as the development alternative:

- `sdks/node/README.md` + `docs/integration.md`:
  `npm install @aaboudeif/open-drive`
- `sdks/python/README.md` + `docs/integration.md`: `pip install open-drive-sdk`
- `sdks/php/README.md` + `docs/integration.md`:
  `composer require aboudeif/open-drive` (only after the Packagist
  submission of the mirror above is verified in a clean project)
- Update this file's status table and doc 06 P-17 accordingly.
