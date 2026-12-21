# Release notes

One file per version, named after its tag (for example `v0.3.11.md`). Each file starts with a level-one heading that holds the release motto. Next comes a one-line summary of the release. Then the sections New & Noteworthy, Fixes and Breaking changes. Write "Breaking changes: None." when there are none.

The file is the source of the GitHub release page. A later change to the file on main updates that page.

Releases before v0.3.11 have no file here. Their notes are on the GitHub release pages.

## How to release

1. Change `version` in `Cargo.toml` and `Cargo.lock` and add `release-notes/v<version>.md` in the same pull request.
2. Merge it and wait until CI on `main` is green.
3. Push the tag `v<version>`. CI builds the Docker image for it.
4. Create the release: `gh release create v<version> --verify-tag --title v<version> --notes-file release-notes/v<version>.md`
