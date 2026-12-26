# Contributing

Everyone here follows the [Code of Conduct](.github/CODE_OF_CONDUCT.md).

## How to contribute

### Issues

- Report security issues privately, as [SECURITY.md](.github/SECURITY.md) describes.
- Read the [goals, non-goals and decisions](docs/architecture/README.md) before you propose a change.
- Open an issue first for new features, bigger changes and changes to a decision. Open the pull request once the maintainer agrees.

### Pull requests

- Small fixes don't need an issue.
- A pull request changes one thing. If it changes behavior, it includes tests and a changelog entry.
- At most five open pull requests per person. Drafts don't count.
- Only you and the maintainer add commits to your pull request.
- `cargo fmt --check`, `cargo test` and the integration tests in `tests/` must pass.
- Fill in the pull request template.
- Pull requests are squash-merged. The title becomes the commit subject, so it follows [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/).
- Tick the [Contributor License Agreement](.github/CLA.md) box in the pull request description.

### AI tools

- You can use AI tools.
- Submit only changes you understand: the problem, what the change does and why it's built that way.
- Read and correct everything a tool wrote before you submit it.
- No autonomous agents. A person posts every issue, pull request and comment, or tells a tool to post it.
- Fill in "AI assistance" in the pull request template. If you didn't use AI, write "None".
- Only you and the maintainer can be co-authors of a commit.

## Development

### Build

Rust at the version `rust-version` in `Cargo.toml` names or newer, plus the FFmpeg headers (6.1 or newer), `libclang` and `nasm`:

```bash
sudo apt-get install -y libavformat-dev libclang-dev libswscale-dev nasm
cargo build
```

- Running avet outside the image also needs `ffmpeg`, `ffprobe`, `mkvmerge`, `mkvpropedit`, `FFVship`, `vmaf`, `SvtAv1EncApp`, `SvtAv1EncApp-hdr` and `SvtAv1EncApp-essential` on `PATH`. The Docker image bundles all of them:

```bash
docker build -t avet:test .
```

### Tests

- Unit tests live next to the code, the integration tests in `tests/`.

```bash
cargo fmt --check                       # formatting
cargo test --locked                     # unit tests
docker build -t avet:test .             # the image the integration tests run
cd tests
cargo nextest run                       # all integration tests
cargo nextest run audio::               # only the suite tests/suites/audio.rs
cargo nextest run job::short_join       # only this test
cargo nextest run -j 4                  # at most 4 tests at once, one per CPU core by default
cargo nextest run --partition slice:2/4 # the second of four equal shares of the tests
```

- A failure proptest finds becomes a named unit test. `proptest-regressions/` is gitignored.
- Unit tests are in a `tests` module at the end of the file they test. A module gets a folder only for its submodules, such as `src/job/`.
- A change to the target quality search in `next_probe` keeps `the_measured_curves_are_solved_no_worse_than_before` passing.
- The integration tests are a Rust package of their own in `tests/`, run with [cargo-nextest](https://nexte.st/). They test the binary inside the image `avet:test`, or the one `TEST_IMAGE` names, as it was when the run started. Rebuild it after a change.
- The first test that needs a fixture generates all of them with `tests/src/fixtures/` into `tests/target/fixtures`, or into the folder `AVET_TEST_FIXTURES` names. A change to the image or the generator generates them again. `tests/tools.Dockerfile` adds `dovi-tool`, `hdr10plus-tool` and `mkvtoolnix` for them.
- The fixtures are shared by all tests and read-only. A test copies what it changes or hands to avet. A source that more than one test needs is a fixture, a test builds only what it alone needs.
- A test is an `#[rstest]` function that takes `t: T`. `t.dir` is its scratch folder, which goes away with its containers when the test ends, or after a timeout when the next test starts.
- `t.fail()` and the assertions record a failed check and go on. The test fails at its end, with avet's log and every failed check in its output.
- Assertions use the image's own ffmpeg and mkvtoolnix. `tests/suites/selftest.rs` checks that every assertion fails on a broken file.
- `selftest.rs` fails for an assertion of `tests/src/assert.rs` it never shows failing.
- Tests of all suites run side by side, each in its own process. Blocks sharing a folder, a file or a variable are one test.
- Output avet reads from a tool gets a check in `tests/suites/tools.rs`.
- A test whose source makes avet repair its scene list calls `.scene_repair()` on that run.
- `.software_gpu()` passes `AVET_SOFTWARE_GPU=1`, with which avet accepts the image's software Vulkan device for target quality and scene detection. `target_quality.rs` runs the search that way.
- avet in the tests checks every 0.1 s instead of every 3 s whether a new file still grows, with `AVET_STABLE_INTERVAL_MS=100`. A test of the wait for a copy calls `.stable_interval_ms("")` to keep avet's own interval.
- `tests/local/` is gitignored for trying the image on your own samples.
- Slow a run down with `.cpus()`, not `.cpuset()`. `TEST_CPUS=2` gives every avet in the tests two CPUs.
- While the tests run, leave their containers alone.
- `.github/scripts/screenshots.sh` rebuilds the status view animation in the README from a throwaway avet with generated sample clips. Run it when a change alters what the status view shows.
- The script needs a GPU for target quality and passes it with `--gpus all`. `GPUS=device=1` picks another one.

### Code style

- Rust 2024, formatted with rustfmt. `tests/` is a package of its own: `cargo fmt --check --manifest-path tests/Cargo.toml`.
- Formatters run with their defaults and `.editorconfig`, and CI checks the formatting.
- Shell scripts pass [ShellCheck](https://www.shellcheck.net/) and [shfmt](https://github.com/mvdan/sh): `bash .github/scripts/shell-scripts.sh | xargs -0 shellcheck -S warning` and `bash .github/scripts/shell-scripts.sh | xargs -0 shfmt -d`.
- American English in code, comments, tests and docs.
- Errors are `anyhow::Result` with a `.context()` naming the failed step. A failed job must never stop the scan loop.
- Failures that clear on their own carry `job::Transient` and are retried. Everything else writes a `.failed` marker, which an edit of `encode.toml` lifts.
- Run external tools through `ext::output_with_timeout` and report a non-zero exit with `ext::tool_error`, which classifies a tool stopped from outside and a full disk as transient.
- mkvmerge starts from `ext::mkvmerge` and runs through `ext::mkvmerge_output`.
- Tools fed through a pipe (the encoders, the ffmpeg filter stage, the reference writer, scene detection, the HDR10+ scan and CAMBI) start with `ext::spawn` and drain their stderr with `ext::drain_text`.
- ffmpeg calls on the source name their stream: `-map 0:v:0`, `-map 0:a:<n>`.
- Pixel formats are classified from libavutil's descriptor, not by name.
- Write output and state files under a scratch name, then rename them into place.
- Comment only what the code can't show, in one or two lines.
- Scripts that a workflow or the maintainer runs live in `.github/scripts/`.

### Docs

- Write for someone who uses the project. Every sentence helps them install, use or configure it.
- The README takes a new user from the installation to normal use. No step needs something that only a later section explains.
- Its sections come in this order: Features, Installation, Usage, Configuration or Environment variables, sections only this project has, Documentation, License. Leave out the ones the project doesn't need, except the last two.
- Settings go in the README if one table covers them. Otherwise the README links the page that describes them.
- Special cases and long references go in `docs/<topic>.md`. Documentation in the README links these pages, first what most users need, then special cases, then Architecture and Contributing.
- Short bullets in plain words, one fact each, stated once. No reasons, no recommendations and no comparisons with other software.
- Change only the docs that your change makes wrong or incomplete. Open a separate pull request to reword something or add other sections.
- One line per paragraph or list item, no hard wraps.
- Links to files in this repository and image paths are relative. Link a project or tool at its first mention on each page.
- The AppImage is the recommended way to run avet and comes first in the docs.
- `.github/scripts/folder-overview.py` draws the folder overview in the README.

### External tools

- `ext::external_bin` looks for a tool next to the avet binary first, then on `PATH`.
- A new tool needs the call site, the runtime stage of the `Dockerfile`, the AppDir step in `.github/workflows/appimage.yml`, the "every bundled tool starts" steps in `test.yml`, `appimage.yml` and `build-publish.yml`, its license texts in both artifacts and its entry in the tool list under Build.

### Configuration keys

- A new `encode.toml` key needs its field and default in `src/config.rs`, a check in `Config::validate` if the value can be wrong, a test with an accepted and a rejected value, a row in `docs/configuration.md` and an entry with its default in `docs/encode.example.toml`.
- Document every key in `docs/configuration.md`.
- Keep `#[serde(deny_unknown_fields)]` on every config struct.
- A bound in `Config::validate` is repeated as a `schemars` attribute on its field.
- `docs/encode.schema.json` is built from the config structs and the tables in `docs/configuration.md`, and a unit test fails while it's out of date. `SCHEMA_OUT=docs/encode.schema.json cargo test schema` rewrites it. Each release also carries it as `encode.schema.json`.

### Commits

- Conventional Commits with a short imperative subject.
- If a commit changes several things, list them in the body under the names of the changelog sections, without Markdown headings. Include changes to CI and tests:

```
Added
- avet.dv carries Dolby Vision into the output

Changed
- CI runs each suite on its own runner

Fixed
- Audio from MP4 played 21 ms late
```

### Changelog

- `CHANGELOG.md` follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), with the sections in the order Security, Removed, Changed, Deprecated, Fixed, Added.
- Every commit that changes something for users adds an entry under `Unreleased`. Changes to CI, tests and internal code get none.
- An entry is one short sentence in plain words that anyone understands. Details belong in the README.
- If users have to do something after an update or can no longer do something that worked before, the entry starts with `**Breaking:**` and goes under `Changed` or `Removed`.
- If an entry comes from an issue or a pull request, it ends with the number: `(#12)`. The release turns the numbers into links.
- `sh .github/scripts/changelog.sh check` checks the format.

### Coding agents

- AGENTS.md is this file. Don't add CLAUDE.md, GEMINI.md or agent skills to the repository.
- Read the [goals, non-goals and decisions](docs/architecture/README.md) first. If a goal or decision that affects your change links a file, read that file too.
- If your task goes against a non-goal or a decision, tell the user which one. Look for a concrete case where it causes a problem, and describe that case in the pull request.
- Run the commands under Tests. Report what failed or didn't run.
- Fill in "AI assistance" with the tool, the model and what you wrote. The user checks it before submitting.
- Leave the boxes under Checklist and Contributor License Agreement to the user.
- Open a pull request only when the user asks, and as a draft.

## Maintenance

### Architecture

- [docs/architecture/README.md](docs/architecture/README.md) describes how the project works, its goals, its non-goals and its decisions. It always shows the current state: a pull request that changes a decision also updates its text, and decisions that no longer apply are removed.
- A non-goal is a whole area the project leaves out. A decision is a single change the project won't make, although someone is likely to propose it. Don't list what the code, the README or the docs already show.
- If a goal or decision needs a longer explanation, it also gets its own file, `docs/architecture/<topic>.md`. The README there sums it up and links the file. The file starts with what applies. `## Rationale and alternatives` gives the reasons and compares the other options, and `## Drawbacks` lists the disadvantages.
- If a decision comes from an issue or a pull request, it ends with the number, linked with the full URL: `([#12](https://github.com/ivenos/avet/issues/12))`.
- To refer to a line of `docs/architecture/README.md` in an issue, pull request or review, use a permalink. `gh browse docs/architecture/README.md:12 --commit -n` prints one.

### Releases

- To make a release, run the Release workflow and enter the new version. It has to be higher than the last release.
- If you enter no version, the workflow takes it from the `Unreleased` heading, written as `## [Unreleased] (1.2.0)`. If the heading names a version, only that version or a prerelease of it can be released.
- The workflow runs the tests, turns `Unreleased` into the new version, tags the commit and creates a draft release with the AppImages, `encode.schema.json` and the notes from `CHANGELOG.md`.
- The version of a prerelease ends in `-alpha.N`, `-beta.N` or `-rc.N`. A prerelease gets no section in the changelog. Its notes come from `Unreleased`, which stays as it is until the next release.
- If a run failed or you pushed a tag by hand, the tag has no release yet. Re-run the failed jobs, or run the Release workflow with the version of the tag.
- The workflow refuses a tag that is older than the newest release, unless it is a prerelease.
- Every release publishes the image to GHCR and Docker Hub, for amd64 and arm64. A release also updates the `latest` tag, a prerelease doesn't. Every commit on `main` updates the `dev` tag.
- A release updates the description on Docker Hub. To update it without a release, run the Docker Hub workflow.
- Images build in this repository's own jobs, not with docker/github-builder.
- The AppImages and `encode.schema.json` also have a signed record of the commit and workflow that built them.
- The git tag is the version. `Cargo.toml` stays at `0.0.0`.
- A published release is final. Don't change its tag or files.
- The prerelease `dev` is the exception: a commit on `main` that affects the AppImage or changes a workflow replaces its files and notes and moves its tag. If it's missing, the workflow creates it.
- Immutable releases stay off, because the workflow couldn't update the `dev` release with them.
- Rebuild the README animation before every release.

### Dependencies

- `Cargo.lock` is committed and CI builds with `--locked`.
- The pinned sources (SVT-AV1, SVT-AV1-HDR, SVT-AV1-Essential, FFMS2, FFmpeg, Vulkan-Headers, MKVToolNix, Vship, libvmaf, Rust) are set in both the `Dockerfile` and `.github/workflows/appimage.yml`. Change them together. `RUST_VERSION` is in `.github/workflows/test.yml` as well, and `rust-version` in `Cargo.toml`.
- Both build FFMS2 for FFVship only and apply the `packaging/ffms2-*.patch` files to it. The `packaging/vship-*.patch` files make FFVship start faster. `FFMS2_VERSION` and the index version in `src/ffms2/index.rs` change together.
- The Ubuntu base image is bumped by hand.
- CI fails while one of these versions differs between the image and the AppImage.
- Pinned sources use release tags. Only a rolling-release source such as SVT-AV1-HDR pins a commit.
- MKVToolNix in the image and the AppImage comes from mkvtoolnix.download, not from Ubuntu.
- The libraries FFmpeg links, such as libopus and libdav1d, come from Ubuntu. None of them is built from source on its own.
- [Renovate](https://docs.renovatebot.com/) opens pull requests for updates and for known vulnerabilities. [Dependabot](https://docs.github.com/en/code-security/dependabot) stays off.
- Renovate merges most updates on its own once CI passes. `.github/renovate.json` lists the ones the maintainer merges.
- After the first release, Renovate adds updates that affect users to the changelog under `Changed`. Don't update dependencies in other pull requests.
- [GitHub Actions](https://docs.github.com/en/actions) and base images use version tags, not commit SHAs or digests.
- If Renovate doesn't track a dependency, add its update to the changelog with `sh .github/scripts/changelog.sh dependency NAME FROM TO`.
- Renovate opens a pull request for a crate only when `Cargo.toml` has to change. The weekly lock file maintenance brings everything else.
- The release adds the crates in `[dependencies]` that moved since the last one, with `.github/scripts/crate-changelog.sh`.
