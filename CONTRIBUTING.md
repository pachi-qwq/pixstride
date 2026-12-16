[English](CONTRIBUTING.md) | [简体中文](CONTRIBUTING.zh-CN.md)

<!-- doc-id: contributing; revision: 3; status: active -->

# Contributing

Pixstride is in design review. Contributions currently cover documentation, review proposals,
repository configuration, CI, and documentation tooling. Start viewer implementation only after
a separate approved task.

## Prepare a change

Read the [style guide](docs/STYLE_GUIDE.md), [terminology](docs/TERMINOLOGY.md), and the
[building guide](docs/en/building.md). Describe the problem and the intended result before
adding a dependency or extending a design. Preserve the distinction between API constraints,
estimates, proposals, and measured behavior.

After the initial `main` branch is published, create a short-lived branch from current `main`:

```sh
git switch main
git pull --ff-only
git switch -c docs/describe-change
```

Use `feat/*`, `fix/*`, `docs/*`, `refactor/*`, `test/*`, or `chore/*` as appropriate.
There is no long-lived `develop` branch.

## Document and check

Update English and Simplified Chinese pages together, with the same document ID and revision
in [the catalog](docs/document-pairs.json). Templates may use English and Chinese in one file.
New terms need a definition, owner, and lifetime. API names and units keep their exact
spelling.

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```

The second command tests the documentation checker, not the viewer.

## Open a pull request

Use a focused PR that explains the problem, final behavior, evidence, and remaining risks.
Use the provided template. Conventional Commits are recommended, for example
`docs: define overview page`. No commit-hook framework is required.

The normal flow is checks, maintainer review, squash merge, delete the merged feature branch.
Agents need the owner's explicit authorization before any push or remote-setting change.

Keep private images, generated large files, machine reports, local absolute paths, and
credentials out of commits and issue attachments.
