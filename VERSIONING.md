# Version numbers

hoyoMI Launcher follows [Semantic Versioning 2.0.0](https://semver.org/). This page says what that means here: what a version looks like, which number goes up when, and what has to agree with it.

## What a version looks like

| Stage | Form | Example |
| --- | --- | --- |
| Beta: everything before the first stable version | `0.MINOR.PATCH-beta` | `0.7.1-beta` |
| Release candidate of a stable version | `MAJOR.MINOR.PATCH-rc.N` | `1.0.0-rc.1` |
| Stable | `MAJOR.MINOR.PATCH` | `1.0.0` |

Nothing else is used: no fourth number, no letters after a number, no build metadata.

## Which number goes up

The headings a release has in `CHANGELOG.md` decide it (`CHANGELOG.zh-CN.md` says the same in Chinese).

| The release has | Number | The rest |
| --- | --- | --- |
| Only **Fixed** or **Security** | `PATCH` + 1 | |
| Anything under **Added**, **Changed**, **Deprecated** or **Removed** | `MINOR` + 1 | `PATCH` back to 0 |
| Something a user has that is not carried over (settings, the record of an installed game), once past `1.0.0` | `MAJOR` + 1 | `MINOR` and `PATCH` back to 0 |

- `MAJOR` stays `0` during the beta. A beta release that does not carry something over is a `MINOR` one and says so first thing in its changelog entry.
- `1.0.0` is the first stable version. It is released when the list of what is not implemented in the README is empty or accepted as it stands.
- A release candidate is `-rc.1`, then `-rc.2` and so on, of the version it is a candidate for. The stable version is the last candidate rebuilt under its own number, with nothing else changed.
- A release with a mistake in it is not withdrawn or published again under the same number. The fix is the next `PATCH`.

## Order

Versions sort as Semantic Versioning says: by `MAJOR`, `MINOR` and `PATCH` as numbers, and a version with a suffix comes before the same version without one.

```
0.1.0-beta.6.1 < 0.7.0-beta < 0.7.1-beta < 0.8.0-beta < 1.0.0-rc.1 < 1.0.0-rc.2 < 1.0.0 < 1.0.1
```

The launcher's own comparison is `src/version.rs`; its tests include this line.

## Pre-releases and who gets them

A version with a suffix (`-beta`, `-rc.N`) is a pre-release:

- its GitHub release is marked as one;
- the launcher's self-update offers it only to a launcher that is itself a pre-release. A stable launcher is offered stable versions only; a pre-release launcher is offered whichever is newest.

## What has to agree

One version is one commit on `main`, one tag and one GitHub release.

| Where | What |
| --- | --- |
| `Cargo.toml` | `version = "0.7.0-beta"` |
| `CHANGELOG.md` and `CHANGELOG.zh-CN.md` | a section `## [0.7.0-beta] - 2026-12-24` and its link at the bottom |
| Tag | `v0.7.0-beta` |
| GitHub release | titled with the tag; its text is that section of both changelogs, English first |

The tests fail if the version does not have one of the forms above or if either changelog has no section for it, and the release workflow refuses a tag that is not the version in `Cargo.toml`. So a release that does not follow this page does not get built.

## Versions from before this page

The first releases counted betas of one version: `0.1.0-beta.1` to `0.1.0-beta.6`, and then `0.1.0-beta.6.1`. They keep their names. In the terms of this page they would have been `0.1.0-beta` to `0.6.0-beta` and `0.6.1-beta`. The first version under it adds something, which makes it `0.7.0-beta`. Every version under this page sorts after all of them, so launchers of those versions update as usual.
