<div align="center">

# V I C T O R Y X

### Repository governance

![Settings](https://img.shields.io/badge/Settings-Checklist-E21224?style=for-the-badge)
![Status](https://img.shields.io/badge/Status-Applied-22A06B?style=for-the-badge)

</div>

The repository settings the project relies on, as a checklist for a maintainer with admin rights. **Nothing here applies itself.** The `gh api` calls are written out to be run after the owner approves them, in this order, from a shell signed in with `gh auth login` as an admin. Each block can be checked afterwards with the `gh api` GET of the same path.

```powershell
$REPO = 'VictoryX-dev/VictoryX'
```

## Status

| Setting | State |
| :--- | :--- |
| Branch protection for `main` | 🟢 Applied 2026-12-03, with the single-maintainer review settings below |
| Actions: read-only token, allowed actions | 🟢 Applied 2026-12-03 |
| Approval for first-time contributors' workflow runs | 🟢 Applied 2026-12-03 |
| Environment `stable-release` with a required reviewer | 🟢 Applied 2026-12-03 (reviewer: the repository owner) |
| Tag rules for `v*` and `dev-*` | 🟢 Applied 2026-12-03 |
| Secrets and variables for CI and releases | 🟢 Applied 2026-12-03 |
| Discussions and labels | 🟢 Enabled; the discussion categories are set in the web interface |
| CODEOWNERS | 🟢 `@VictoryX-dev`, the repository owner |

### As applied with one maintainer

The repository belongs to a user account with a single maintainer, and GitHub does not let an author approve their own pull request. Until a second maintainer joins, three settings therefore differ from the target written out below:

- `main`: pull requests only, all eight checks required, linear history, no force pushes, administrators included, but `required_approving_review_count` is `0`, with `require_code_owner_reviews` and `require_last_push_approval` off. Raise the count to `1` and turn both on when a second maintainer can review.
- Environment `stable-release`: the reviewer is the repository owner (a user, not a team), with `prevent_self_review` off, so the owner approves a stable release they started.
- There are no teams on a user account: wherever a section below says "maintainers team", read "the repository owner and the collaborators with write access".

## 1. Branch protection for `main`

- [ ] Pull requests only, no direct pushes (administrators included).
- [ ] One approving review, from a code owner, dismissed when new commits are pushed. The last push must be approved by someone other than its author.
- [ ] Required status checks: the CI job names in `.github/workflows/ci.yml`, exactly as below. The branch must be up to date before merging.
- [ ] Linear history, conversations resolved, no force pushes, no deletion.

Required checks, which are the job names in `ci.yml`:

| Check | What it runs |
| :--- | :--- |
| `Format` | `scripts/ci.ps1 -Step fmt` |
| `Clippy` | `scripts/ci.ps1 -Step clippy` |
| `Tests` | `scripts/ci.ps1 -Step test` (CPU and WARP software-renderer tests) |
| `Tests (diagnostics)` | `scripts/ci.ps1 -Step test-diagnostics` |
| `Launcher` | `scripts/ci.ps1 -Step launcher` |
| `Restricted content` | `scripts/check-restricted.ps1` |
| `Package (dry run)` | `scripts/build-release.ps1 -Configuration Release` without third-party binaries |
| `CI result` | requires all of the above |

```powershell
@'
{
  "required_status_checks": {
    "strict": true,
    "checks": [
      {"context": "Format"}, {"context": "Clippy"}, {"context": "Tests"},
      {"context": "Tests (diagnostics)"}, {"context": "Launcher"},
      {"context": "Restricted content"}, {"context": "Package (dry run)"},
      {"context": "CI result"}
    ]
  },
  "enforce_admins": true,
  "required_pull_request_reviews": {
    "dismiss_stale_reviews": true,
    "require_code_owner_reviews": true,
    "required_approving_review_count": 1,
    "require_last_push_approval": true
  },
  "restrictions": null,
  "required_linear_history": true,
  "allow_force_pushes": false,
  "allow_deletions": false,
  "required_conversation_resolution": true
}
'@ | gh api -X PUT "repos/$REPO/branches/main/protection" --input -
```

The same applies to `development` if that branch is used: the same call with `branches/development`.

## 2. Actions

- [ ] The workflow token reads by default. Only the release workflow's publishing jobs ask for `contents: write`.
- [ ] Workflows may not approve pull requests.
- [ ] Only GitHub's own actions and the pinned third-party action (`Swatinem/rust-cache`) may run.

```powershell
gh api -X PUT "repos/$REPO/actions/permissions/workflow" -f default_workflow_permissions=read -F can_approve_pull_request_reviews=false
gh api -X PUT "repos/$REPO/actions/permissions" -F enabled=true -f allowed_actions=selected
@'
{ "github_owned_allowed": true, "verified_allowed": false, "patterns_allowed": ["Swatinem/rust-cache@*"] }
'@ | gh api -X PUT "repos/$REPO/actions/permissions/selected-actions" --input -
```

## 3. Workflow runs from first-time contributors

- [ ] Workflow runs from forks wait for a maintainer's approval when the contributor is new to the repository. CI uses `pull_request`, never `pull_request_target`, so a fork's run has a read-only token and no secrets.

```powershell
gh api -X PUT "repos/$REPO/actions/permissions/fork-pr-contributor-approval" -f approval_policy=first_time_contributors
```

## 4. Environment `stable-release`

- [ ] Stable releases (`release.yml`, job `Publish stable release`) wait for approval by the maintainers team.
- [ ] They deploy only from `main` and from `v*.*.*` tags.

```powershell
$team = gh api "orgs/VictoryX-dev/teams/maintainers" --jq .id   # the real team, see CODEOWNERS
@"
{
  "wait_timer": 0,
  "prevent_self_review": true,
  "reviewers": [ { "type": "Team", "id": $team } ],
  "deployment_branch_policy": { "protected_branches": false, "custom_branch_policies": true }
}
"@ | gh api -X PUT "repos/$REPO/environments/stable-release" --input -
gh api -X POST "repos/$REPO/environments/stable-release/deployment-branch-policies" -f name=main -f type=branch
gh api -X POST "repos/$REPO/environments/stable-release/deployment-branch-policies" -f name='v*.*.*' -f type=tag
```

Development pre-releases need no environment. The release workflow publishes them automatically after CI passes on `main`, as the owner decided.

## 5. Tag rules

- [ ] Release tags cannot be moved or deleted once published. The release workflow creates tags; it never moves one (`scripts/publish-release.ps1` refuses).
- [ ] Stable tags `v*` may be created only by maintainers. Pushing one starts the stable release, which still waits for the environment's approval.

```powershell
@'
{
  "name": "Release tags",
  "target": "tag",
  "enforcement": "active",
  "conditions": { "ref_name": { "include": ["refs/tags/v*", "refs/tags/dev-*"], "exclude": [] } },
  "rules": [ { "type": "deletion" }, { "type": "non_fast_forward" }, { "type": "update" } ]
}
'@ | gh api -X POST "repos/$REPO/rulesets" --input -
```

## 6. Secrets and variables

| Name | Kind | Used by | Content |
| :--- | :--- | :--- | :--- |
| `RESTRICTED_PATTERNS` | secret | `ci.yml` (pushes only), `release.yml` | The private restricted-content rules (the names that must not appear in prose). Kept outside the repository. Format: `scripts/restricted/patterns.txt`. |
| `RESTRICTED_TOKEN_SHA256` | secret | the same | Optional: SHA-256 of lower-cased words that must not appear, one per line. |
| `FIDELITYFX_SDK_URL` | variable | `release.yml` | The AMD FidelityFX SDK release archive on AMD's GPUOpen GitHub (`https://github.com/GPUOpen-LibrariesAndSDKs/...`). The DLLs must match `packaging/third-party.txt`. |
| `FIDELITYFX_SDK_RELEASE` | variable | `release.yml` | That SDK's version, for the package manifest (for example `2.4.0`). |
| `AGILITY_SDK_VERSION` | variable | `release.yml` | Optional; default `1.620.2`, matching `runtime/apps/victory/src/agility.rs`. |
| `SDL3_VERSION` | variable | `release.yml` | Optional; default `3.4.22`, pinned in `packaging/third-party.txt`. |
| `DXC_URL` | variable | `release.yml` | Optional; default Microsoft DirectXShaderCompiler `v1.8.2502`, pinned in `packaging/third-party.txt`. |

```powershell
gh secret set RESTRICTED_PATTERNS --repo $REPO < restricted-private-patterns.txt
gh variable set FIDELITYFX_SDK_URL --repo $REPO --body '<AMD release archive URL>'
gh variable set FIDELITYFX_SDK_RELEASE --repo $REPO --body '2.4.0'
```

Pull requests never receive secrets. Their restricted-content check runs only the public rules. The private rules run on every push to `main` and in every release build, which fails without them.

## 7. Discussions and labels

- [ ] Discussions on, with the categories *Q&A* and *Ideas* (`.github/ISSUE_TEMPLATE/config.yml` links them).
- [ ] The labels the issue forms and Dependabot apply.

```powershell
gh api -X PATCH "repos/$REPO" -F has_discussions=true
$labels = @{
  'bug' = 'B60205'; 'triage' = 'F59E0B'; 'rendering' = 'E21224'; 'performance' = '22A06B'
  'proposal' = 'C5DEF5'; 'dependencies' = '0366D6'; 'ci' = 'BFD4F2'; 'known issue' = 'F59E0B'
}
foreach ($l in $labels.Keys) { gh label create $l --repo $REPO --color $labels[$l] --force }
```

Discussion categories are created in the web interface (Settings → General → Discussions); the API has no call for them.

## 8. Before the first release

- [ ] CODEOWNERS: replace the placeholder team with real teams.
- [ ] Every required check has run once on a pull request, so GitHub knows the names before they are required.
- [ ] `Restricted content` passes on `main` with the private rules.
- [ ] A first pre-release: check its packages, `THIRD-PARTY-BINARIES.txt`, the checksums and the notes.
