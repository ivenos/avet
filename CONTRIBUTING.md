# Contributing

Everyone here follows the [Code of Conduct](.github/CODE_OF_CONDUCT.md).

## How to contribute

### Issues

- Ask questions with the Question form.
- Report security issues privately, as [SECURITY.md](.github/SECURITY.md) describes.
- Read the [decisions](docs/decisions/README.md) before you propose a change.
- Bigger changes, new features and anything that touches a decision start as an issue. Wait for the maintainer's go-ahead there before you open a pull request.
- A declined request is closed as not planned. It gets a row in the decisions if others would likely propose it again.

### Pull requests

- Small fixes go straight to a pull request.
- One concern per pull request, with tests and a changelog entry for behavior changes.
- At most five open pull requests per person. Drafts don't count.
- Only the author of a pull request and the maintainer commit to it.
- `cargo fmt --check`, `cargo test` and the integration tests in `tests/` must pass.
- Fill in the pull request template. The test plan names the sources, profiles and suites you ran.
- Pull requests are squash-merged. The title becomes the commit subject, so it follows [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/).
- Tick the [Contributor License Agreement](.github/CLA.md) box in the pull request description.

### AI tools

- AI tools are fine.
- You understand the problem, what your change does and why it's built that way.
- Read and correct everything a tool wrote before you submit it.
- No autonomous agents. Every issue, pull request and comment is posted by a person, or by a tool that person told to post it.
- Fill in "AI assistance" in the pull request template, with "None" if you used no AI.
- Commits name no co-authors besides the author of the pull request and the maintainer.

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
- Unit tests of a module live in a file of their own, those of `src/job.rs` in `src/job/tests.rs`.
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
- A comment records only what the code can't show, in one or two lines.
- Scripts that a workflow or the maintainer runs live in `.github/scripts/`.

### Docs

- Write for someone who uses the project. Every sentence helps them install, use or configure it.
- The README covers what the project does, how to install it and how to use it. The full reference, such as every option or the API, lives in `docs/<topic>.md`, and the README links it. A reference that is short and is the usage itself stays in the README.
- The reference describes what each option does, without recommendations or claims like "better". The feature list may name what the project can do.
- Short bullets in plain words, one fact each. No subordinate clauses and no comparisons with other software.
- A rule is stated once, without its reasons.
- A pull request changes only the docs its change makes wrong or incomplete. Rewording and new sections go in pull requests of their own.
- One line per paragraph or list item, no hard wraps.
- Links to files in this repository and image paths are relative.
- Link a project or tool at its first mention on each page.
- The AppImage comes first wherever the docs name both ways to install.

### External tools

- `ext::external_bin` looks for a tool next to the avet binary first, then on `PATH`.
- A new tool needs the call site, the runtime stage of the `Dockerfile`, the AppDir step in `.github/workflows/appimage.yml`, the "every bundled tool starts" steps in both workflows, its license texts in both artifacts, and its entry in the tool list under Build and in the README's license section.

### Configuration keys

- A new `encode.toml` key needs its field and default in `src/config.rs`, a check in `Config::validate` if the value can be wrong, a test with an accepted and a rejected value, and a row in `docs/configuration.md`.
- A key that is not in `docs/configuration.md` does not exist.
- Keep `#[serde(deny_unknown_fields)]` on every config struct.
- A bound in `Config::validate` is repeated as a `schemars` attribute on its field.
- `docs/encode.schema.json` is built from the config structs and the tables in `docs/configuration.md`, and a unit test fails while it's out of date. `SCHEMA_OUT=docs/encode.schema.json cargo test schema` rewrites it. Each release also carries it as `encode.schema.json`.

### Commits

- Conventional Commits with a short imperative subject.
- A commit that does more than one thing lists its changes in the body, under the changelog section names as plain words. Changes to CI and tests are listed there too:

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
- Every commit that changes something for users adds its entry under `Unreleased`. CI, tests and refactoring stay out.
- The `Unreleased` heading can name the next version, such as `## [Unreleased] (1.2.0)`. It is higher than the last release. A release then takes only that version or a prerelease of it.
- An entry is one short sentence in plain words that anyone understands. Details belong in the README.
- What users have to act on after an update starts with `**Breaking:**` and goes under `Changed` or `Removed`.
- An entry that goes back to an issue or a pull request ends with its number: `(#12)`. The release turns the numbers into links.
- No emojis or arrow characters. Versions are joined with `->`.
- `sh .github/scripts/changelog.sh check` checks the format.

### Coding agents

- AGENTS.md is this file. Don't add CLAUDE.md, GEMINI.md or agent skills to the repository.
- Read the [decisions](docs/decisions/README.md) first, and the linked file of each decision your change touches.
- If your task goes against a decision, tell the user which one and check whether you bring a case or finding it doesn't cover. Name that case in the pull request.
- Run the commands under Tests. Report what failed or didn't run.
- Fill in "AI assistance" with the tool, the model and what you wrote. The user checks it before submitting.
- Leave the boxes under Checklist and Contributor License Agreement to the user.
- Open a pull request only when the user asks, and as a draft.

## Maintenance

### Decisions

- Every decision is a row in [docs/decisions/README.md](docs/decisions/README.md). IDs count up from ADR-0001.
- A row records a decision that rules out a change someone would likely propose. What the code, the README or the docs already show gets no row.
- A decision with weighed options or consequences for the design also gets a file `NNNN-title-with-dashes.md` in the [MADR 4.0.0 minimal format](https://github.com/adr/madr/blob/4.0.0/template/adr-template-minimal.md). Its row links the file, with the file's title as link text.
- A row that gets a file keeps its ID.
- Decisions aren't rewritten. A change of course gets a new ID, and the old row reads `Replaced by ADR-NNNN. ~~old decision~~`.
- A decision is discussed in its issue and lands with the pull request that implements it.
- A decision that goes back to an issue or a pull request ends with its number, linked with the full URL: `([#12](https://github.com/ivenos/avet/issues/12))`.
- `sh .github/scripts/decisions.sh` checks the table against the files.

### Releases

- Run the Release workflow with the new version, such as `1.5.0`, or leave it empty to take the version that the `Unreleased` heading names. It runs the tests, turns `Unreleased` into that version, tags the commit and builds a draft release with the AppImages, `encode.schema.json` and the notes from `CHANGELOG.md`.
- A prerelease such as `2.0.0-beta.1` or `2.0.0-rc.1` tags the commit without a section of its own. Its notes come from `Unreleased`, which the next release turns into its version.
- A tag pushed by hand builds the draft too, from the section of its version.
- Every release and every tag pushed by hand publishes the image to GHCR and Docker Hub, for amd64 and arm64. A release moves `latest`, a prerelease such as `v2.0.0-rc.1` does not. Commits on `main` publish `dev`.
- Every image carries an SBOM and a build provenance, and GitHub keeps a signed build provenance of it.
- A release updates the description on Docker Hub. The Docker Hub workflow updates it in between.
- Images build in this repository's own jobs, not with docker/github-builder.
- GitHub also keeps a signed build provenance of the AppImages and `encode.schema.json`.
- The git tag is the version. `Cargo.toml` stays at `0.0.0`.
- A published release is final. Its tag and files can't change.
- Rebuild the README animation before every release.

### Dependencies

- `Cargo.lock` is committed and CI builds with `--locked`.
- The pinned sources (SVT-AV1, SVT-AV1-HDR, SVT-AV1-Essential, FFMS2, FFmpeg, Vulkan-Headers, MKVToolNix, Vship, libvmaf, Rust) are set in both the `Dockerfile` and `.github/workflows/appimage.yml`. Change them together. `RUST_VERSION` is in `.github/workflows/test.yml` as well, and `rust-version` in `Cargo.toml`.
- Both build FFMS2 for FFVship only and apply the `packaging/ffms2-*.patch` files to it. `FFMS2_VERSION` and the index version in `src/ffms2/index.rs` change together.
- The Ubuntu base image is bumped by hand.
- CI fails while one of these versions differs between the image and the AppImage.
- Pinned sources use release tags. Only a rolling-release source such as SVT-AV1-HDR pins a commit.
- MKVToolNix in the image and the AppImage comes from mkvtoolnix.download, not from Ubuntu.
- The libraries FFmpeg links, such as libopus and libdav1d, come from Ubuntu. None of them is built from source on its own.
- [Renovate](https://docs.renovatebot.com/) opens the bumps and the fixes for known vulnerabilities. [Dependabot](https://docs.github.com/en/code-security/dependabot) stays off.
- Renovate merges every update on its own once CI passes, except for these, which the maintainer merges:
  - major updates, other than those of [GitHub Actions](https://docs.github.com/en/actions) and of tools that only build or test
  - minor updates of the base image, other than those of `alpine`
  - updates of `actions/attest`, `peter-evans/dockerhub-description` and `softprops/action-gh-release`
  - a package that replaces another
- Renovate opens lock file maintenance and updates of test tools only on Saturdays and Sundays.
- From the first release on, Renovate adds the bumps that reach users to the changelog under `Changed`, not GitHub Actions, test tools or lock file refreshes. The release adds the numbers of their pull requests. Other pull requests don't bump dependencies.
- GitHub Actions and base images stay on version tags, not commit SHAs or digests.
- A dependency that Renovate doesn't track goes into the changelog with `sh .github/scripts/changelog.sh dependency NAME FROM TO`.
- Renovate opens a pull request for a crate only when `Cargo.toml` has to change. The weekly lock file maintenance brings everything else.
- The maintainer also merges updates of SVT-AV1-HDR, SVT-AV1-Essential and Vship. MKVToolNix counts every release as major and merges on its own.
- The release adds the crates in `[dependencies]` that moved since the last one, with `.github/scripts/crate-changelog.sh`.
