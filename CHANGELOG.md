# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Security

- Target quality with `max_cambi` keeps its pipe in a private temp folder, so another user on the machine can't make it fail.

### Changed

- The Docker image is about 100 MB smaller.
- Ctrl+C in a terminal lets the current file finish, like `SIGTERM`. A second Ctrl+C stops at once.
- Each job spends a few seconds less on the steps before and after the encode.

### Fixed

- An `encode.toml` that isn't a regular file no longer stops avet for every profile.
- Xvid video with B-frames in Matroska or MP4 no longer turns gray and smeared after the first chunk.
- Interlaced 4:2:2 and 4:4:4 video no longer loses two picture rows when it's cropped.
- HDR10+ from joined MPEG-TS recordings whose times start over lands on the right frames.
- Copied LATM AAC from a DVB recording stays in sync with an encoded video when a subtitle starts before the picture.
- Copy mode keeps picture and sound in sync for MPEG-TS recordings that start mid-GOP.
- Copy mode leaves out the video of a transport stream's other programs, like their sound and subtitles.
- A text subtitle that starts after the container start but before the picture now starts at the first picture.
- An audio language whitelist that matches no tagged track keeps all audio tracks, also next to an untagged one.
- An empty `INPUT_DIR` or `OUTPUT_DIR` uses the default folder instead of the working directory.
- avet refuses to start when `OUTPUT_DIR` is a folder under `INPUT_DIR` mounted a second time, instead of encoding its own output again and again.
- A damaged resume state no longer marks a video `.failed`, avet starts that part over.
- A second stop signal also ends the encoders and other tools avet started, when it runs outside a container.
- Target quality measures a chunk once more when FFVship crashes, instead of marking the video `.failed`.
- A job resumed with more CPUs than it started on keeps its finished chunks.
- Target quality works on full-range sources.
- Target quality scores a chunk whose frames change size correctly when it measures it after a restart.
- A video over 240 fps with target quality no longer fails when its chunks are merged.
- A file whose metadata makes a tool's arguments too long gets `.failed` instead of being retried forever.
- An empty `RUST_LOG` logs at `info` instead of hiding every line.
- The image and the AppImage include the license texts of the third-party code in SVT-AV1 and SVT-AV1-HDR.

### Added

- First release.
- SVT-AV1-Essential as a third encoder, with `encoder = "svt-av1-essential"`.
- `title` in `[audio]` and `[subtitles]` names every track from a template, such as `"{format} {channels} ({codec})"`.
- `provenance = true` in `[avet]` writes how each encoded track was made into its tags.
- `avet retitle` gives finished files new track titles without encoding them again.

[Unreleased]: https://github.com/ivenos/avet/commits/main
