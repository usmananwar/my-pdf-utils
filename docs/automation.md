# Branch promotion

## Branch roles

- `main` is the stable, default branch.
- `develop` is the promoted integration branch.
- `usman_develop` is the integration rung where feature and fix branches land.
- Feature and fix branches are integrated through a local merge into
  `usman_develop`, then pushed to the repository.

## Automatic promotion

Every push to `usman_develop` starts the
`.github/workflows/auto-promote.yml` workflow. It compares the two integration
branches and exits successfully without opening a pull request when
`usman_develop` has no commits ahead of `develop`. Otherwise, it creates or
reuses the open `usman_develop` → `develop` pull request and merges it with a
merge commit. The workflow never deletes `usman_develop`.

The workflow is serialized so concurrent pushes do not race to create or merge
duplicate pull requests. Reusing the existing pull request and checking for
commits ahead makes promotion idempotent. Only pushes to `usman_develop`
trigger this workflow; merges into `develop` cannot trigger it, so promotion
does not loop.

Landing work on `usman_develop` now promotes it to `develop` automatically.
The promotion is performed by the workflow's repository token, with only the
contents and pull-request write permissions needed for this operation.

## Required repository setting

Repository administrators must allow GitHub Actions workflows to create and
approve pull requests (`can_approve_pull_request_reviews=true`) in the
repository's Actions workflow permissions. GitHub requires this setting before
the workflow's `GITHUB_TOKEN` can create the promotion pull request. The
repository's default workflow token permissions can remain read-only; the
promotion workflow grants write permissions only to its own job.

## Failures and manual recovery

The workflow retries temporary not-yet-mergeable states for a bounded period.
If the pull request remains blocked, has a conflict, or cannot be merged, the
workflow run fails and reports the pull request state. Check the failed run
and its pull request for diagnostics, resolve the underlying issue, and push
the resolution to `usman_develop` to trigger another attempt. A promotion
pull request from `usman_develop` to `develop` can also be created or merged
manually if needed.
