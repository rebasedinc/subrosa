# Migrate CI

Preserve the checks that protect the existing branch. Start with a shadow job when the team wants to compare both workflows.
A shadow job runs alongside the required job until the team accepts its results.

## Inventory each job

1. Read the workflow and its included scripts, reusable workflows, actions, and templates.
   Look in `.github/workflows/`, `.gitlab-ci.yml`, `.circleci/`, `.buildkite/`, and the project's other CI files.
2. Record each job's OS, architecture, compiler, packages, features, selectors, external services, and outputs.
   Include path filters, required check names, partitioning, cache access, and artifact consumers.
3. For each job, map each step to a native check or record why the old step stays.
   Preserve compiler-version matrices, coverage thresholds, Cargo consumers, and required reports.
4. Check release support for the actual runner architecture and system libraries.
   Keep Cargo for unsupported hosts or toolchains. Confirm protected branch requirements with the team.

## Select checks and reports

| Workflow | Command or decision |
| --- | --- |
| Evaluate CI on Cargo manifests | Run `sr ci --locked` in an optional job with a committed `Cargo.lock`. This checks and tests the workspace. |
| Required native checks | Set `[policy] required` to the checks the project needs. Run `sr ci --locked`. Keep any external check without equivalent coverage. |
| Changes since a base | Unsharded `sr ci --locked --since <base>...` uses the merge base. Fetch the base commit. Use `sr check --since <base>... --plan` to inspect selection. |
| Verify a reused test pass | Use `sr test --verify-reuse` or `sr ci --verify-reuse` at the frequency the team chooses. |
| JUnit | Run `sr test --locked --junit <file>` for the intended scope. Preserve the upload on failure. Configure the CI reporter to read that path. |
| Coverage | Use `sr test --locked --coverage lcov` for an lcov consumer. Keep another step for Cobertura or minimum coverage when required. |
| Machine-readable output | Read one record per line from `sr --format json ci --locked`. Use the process exit status for the job result. |
| Dependency updates | Use the native scheduled update workflow for matching Cargo schedules. Keep alerts, other ecosystems, and custom policies until their replacements work. |

## Split native CI across jobs

1. Generate the plan with `sr --format json ci --plan --shards <n> > plan.json`.
2. Give every shard the same plan, source revision, and `sr` release.
3. Run `sr ci --partition <k>/<n> --plan-file plan.json --record record-<k>.json` for each shard. Number shards from one.
4. Upload each record, including records from failed shards. Make the verifying job depend on every shard.
5. Run `sr ci verify` with the plan followed by each record path. Require the verifying job after comparison with the previous jobs.

| Host | Base for changed work | Shard index |
| --- | --- | --- |
| GitHub Actions | Fetch `origin/${{ github.base_ref }}` for pull requests. Use its merge base with `HEAD`. | Give each matrix entry a one-based index. |
| GitLab CI | Use `CI_MERGE_REQUEST_DIFF_BASE_SHA` in merge request pipelines. | Use `CI_NODE_INDEX` and `CI_NODE_TOTAL` with a numbered parallel job. |
| CircleCI | Fetch the project's configured base branch. | Add one to `CIRCLE_NODE_INDEX`. Use `CIRCLE_NODE_TOTAL` for the count. |
| Buildkite | Fetch `BUILDKITE_PULL_REQUEST_BASE_BRANCH` for pull requests. | Add one to `BUILDKITE_PARALLEL_JOB`. Use `BUILDKITE_PARALLEL_JOB_COUNT` for the count. |

## Keep the store and move the jobs

1. Match the CI cache to the host OS and architecture. Restore the default branch's store for reads.
   Save it from trusted default-branch jobs. Preserve other caches while jobs still need them.
2. On GitHub Actions, pin Subrosa Action to its full release commit. The action installs its default signed CLI release.
   Use `contents: read` for the job and `persist-credentials: false` for checkout. [Action and workflow example](https://github.com/rebasedinc/subrosa-action)
3. For other CI hosts, use the matching installer and the host's cache. Label a recipe unverified until it passes there.
   Compare the shadow job's named cases, reports, artifacts, and exit status with the existing job.
   For a GitLab cache, set `SUBROSA_STORE` below `CI_PROJECT_DIR` and exclude that directory from version control and workspace globs.
   Use a read-only cache policy in merge requests. Attach JUnit output with `artifacts:reports:junit`.
4. Check the installed release before you replace a team cache. Version 0.1.0 shares native macOS Arm64 release libraries.
   This checkout also supports GNU/Linux x64 and Arm64 and Windows x64 with MSVC.
   Confirm a signed hit in a fresh store on each host before you remove its existing cache.
5. Select a supported signed-record endpoint and blob store. Options include S3-compatible storage, Azure Blob, Google Cloud Storage, and a shared directory.
   An OCI registry holds blobs. Keep the signing key with the trusted publisher. Preserve read-only access for pull requests.
6. Record new permissions and branch protection changes for the owner. Obtain approval for any remote change.
   Switch required checks after the owner accepts the comparison. Remove old jobs only when their last consumer has moved.

The CI guide includes host examples, signing, cache policy, and dependency submission. Select the tag matching the installed executable before copying a recipe. [CI guide](https://github.com/rebasedinc/subrosa/blob/main/docs/guides/ci.md)
