[English](CONTRIBUTING.md) | [简体中文](CONTRIBUTING.zh-CN.md)

<!-- doc-id: contributing; revision: 4; status: active -->

# Contributing

Pixstride has a working viewer. The large-image streaming, tile rendering, and viewer UI work has
merged. The `Release` workflow runs when someone pushes a `v*` tag, and tagging and publishing belong
to the owner. Stage D is planned. Do not add its features without approval. Contributions also cover
documentation, review proposals, repository configuration, CI, and the documentation tools.

## Prepare a change

Read the [style guide](docs/STYLE_GUIDE.md), [terminology](docs/TERMINOLOGY.md), and the
[building guide](docs/en/building.md). Write down the problem and the result you want before you add
a dependency or widen a design. Keep API constraints, estimates, proposals, and measured behavior
apart in what you write.

Branch from current `main`:

```sh
git switch main
git pull --ff-only
git switch -c docs/describe-change
```

Use `feat/*`, `fix/*`, `docs/*`, `refactor/*`, `test/*`, or `chore/*` as appropriate.
There is no long-lived `develop` branch.

## Document and check

Update the English page and its Simplified Chinese counterpart together. Then raise the revision in
both page headers and in [the catalog](docs/document-pairs.json). Each pair keeps one document ID.
Templates may hold both languages in one file. A new term needs a definition, an owner, and a
lifetime. API names and units keep their exact spelling.

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```

The second command tests the documentation checker, not the viewer.

## Open a pull request

Keep one pull request to one change. Explain the problem, the behavior you landed, the evidence, and
the risks that remain. Use the provided template. Conventional Commits are recommended, for example
`docs: define overview page`. No commit-hook framework is required.

The normal flow is checks, then maintainer review, then a squash merge. Delete the merged feature
branch afterwards. Agents need the owner's explicit authorization before any push or remote-setting
change.

Keep private images, generated large files, machine reports, local absolute paths, and
credentials out of commits and issue attachments.
