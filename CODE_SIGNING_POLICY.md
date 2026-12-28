# Code signing policy

Windows downloads must be treated as unsigned unless their Authenticode signature verifies successfully.

## Signing scope

This policy covers official Windows artifacts published from the [GitBoost repository](https://github.com/DiscoverBox/gitboost):

- the x64 NSIS installer (`.exe`);
- the x64 MSI installer (`.msi`), when published;
- the project-owned `GitBoost.exe` included in those installers.

macOS artifacts are outside this Authenticode policy. Third-party components are kept under their upstream licenses and signatures and are not signed as GitBoost-owned code.

The Windows installers also contain the CLI at `bin/gitboost.exe` and `wrapper/git.exe`. Protected builds include `gitboost_core.dll`. The signing scope above does not establish the signature status of those files.

Historical releases may be unsigned. A release must not be described as signed unless Windows reports a valid Authenticode signature for the downloaded artifact.

## Team roles

- Authors, committers, and reviewers: [DiscoverBox organization members](https://github.com/orgs/DiscoverBox/people). Trusted members may commit project-owned source and build scripts; external contributions require maintainer review before merge.
- Signing approvers: [DiscoverBox organization owners](https://github.com/orgs/DiscoverBox/people?query=role%3Aowner).

All maintainers and signing approvers must use multi-factor authentication for GitHub and any code-signing service. Every release signing request requires manual approval by a signing approver.

## Trusted source, build, and release process

1. The only trusted source is a version tag in the public `DiscoverBox/gitboost` repository.
2. The version-controlled [GitHub Actions release workflow](.github/workflows/release.yml) runs tests and builds Windows installers from that tagged commit on GitHub-hosted runners. For protected builds, [Native builds](.github/workflows/native-builds.yml) also fetches a prebuilt core library and checks it against the [manifest](protected/manifest.json) in that commit.
3. Product metadata must identify the application as `GitBoost`, and the artifact version must match the release tag and the version in `Cargo.toml`.
4. If code signing is enabled, only artifacts produced by that workflow may be submitted for signing. Each request must remain traceable to its commit, tag, workflow run, and artifact.
5. Any signed artifacts must be published on [GitHub Releases](https://github.com/DiscoverBox/gitboost/releases). Signing credentials and private keys must never be committed to the repository.

## Privacy policy

GitBoost does not contain analytics or advertising SDKs, does not create user accounts, and does not upload settings, routes, health history, diagnostic reports, or Git usage logs to DiscoverBox. Application data is stored locally on the user's device.

GitBoost makes the following network requests to provide its requested functionality:

- It retrieves the public encrypted system-node catalog from configured CDN mirrors at startup and periodically while the application is running.
- Health checks use anonymous Git reads against a public test repository. Scheduled checks follow the interval selected in Settings. A failed read can also trigger a check.
- Automatic discovery, enabled by default in allowlist mode, sends unlisted repository paths to a third-party node for anonymous checks. This may reveal private repository names. The local MCP tool also checks requested repositories through healthy nodes before adding them.
- Nodes handling accelerated Git reads can observe the user's IP address, repository path, and transferred content. Global mode can route any GitHub HTTPS repository through a node. Smart clone retries may contact multiple nodes and then GitHub directly.
- When the user starts a file download, GitBoost may probe multiple nodes with the file path before opening a working URL in the default browser.
- Project and documentation links open their public GitHub destinations in the user's default browser.

These services receive normal connection metadata according to their own privacy policies. GitBoost is intended only for public GitHub repositories and must not be used for private repositories, credentials, tokens, or other sensitive content.

## Verification and incident response

Users should download GitBoost only from the project's GitHub Releases page and verify that any release advertised as signed has a valid Authenticode signature. If the repository, build workflow, or signing account is suspected to be compromised, maintainers will stop signing and publishing affected artifacts, investigate the incident, and work with the relevant certificate provider on certificate revocation when required.
