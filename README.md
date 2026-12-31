<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/avet-logo-on-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset=".github/assets/avet-logo-on-light.svg">
  <img alt="avet" src=".github/assets/avet-logo-auto.svg" width="38%">
</picture>

<a href="https://github.com/ivenos/avet/releases"><picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/github/downloads/ivenos/avet.svg?variant=outline&amp;size=sm&amp;mode=dark&amp;logo=data%3Aimage%2Fsvg%2Bxml%3Bbase64%2CPHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAyNCAyNCIgZmlsbD0ibm9uZSIgc3Ryb2tlPSJjdXJyZW50Q29sb3IiIHN0cm9rZS13aWR0aD0iMiIgc3Ryb2tlLWxpbmVjYXA9InJvdW5kIiBzdHJva2UtbGluZWpvaW49InJvdW5kIj48cGF0aCBkPSJNMjEgMTV2NGEyIDIgMCAwIDEtMiAySDVhMiAyIDAgMCAxLTItMnYtNCIvPjxwYXRoIGQ9Im03IDEwIDUgNSA1LTUiLz48cGF0aCBkPSJNMTIgMTVWMyIvPjwvc3ZnPg%3D%3D&amp;logoColor=3FB950"><img alt="Downloads" src="https://shieldcn.dev/github/downloads/ivenos/avet.svg?variant=outline&amp;size=sm&amp;mode=light&amp;logo=data%3Aimage%2Fsvg%2Bxml%3Bbase64%2CPHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAyNCAyNCIgZmlsbD0ibm9uZSIgc3Ryb2tlPSJjdXJyZW50Q29sb3IiIHN0cm9rZS13aWR0aD0iMiIgc3Ryb2tlLWxpbmVjYXA9InJvdW5kIiBzdHJva2UtbGluZWpvaW49InJvdW5kIj48cGF0aCBkPSJNMjEgMTV2NGEyIDIgMCAwIDEtMiAySDVhMiAyIDAgMCAxLTItMnYtNCIvPjxwYXRoIGQ9Im03IDEwIDUgNSA1LTUiLz48cGF0aCBkPSJNMTIgMTVWMyIvPjwvc3ZnPg%3D%3D&amp;logoColor=1A7F37"></picture></a>
<a href="https://github.com/sponsors/ivenos"><picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/badge/Sponsor.svg?variant=outline&amp;size=sm&amp;mode=dark&amp;logo=githubsponsors&amp;logoColor=DB61A2"><img alt="Sponsor" src="https://shieldcn.dev/badge/Sponsor.svg?variant=outline&amp;size=sm&amp;mode=light&amp;logo=githubsponsors&amp;logoColor=BF3989"></picture></a>

avet is a configuration-driven encoding pipeline for royalty-free video codecs, currently AV1. Its goal is high-quality encodes of films, series and other videos from discs and the web, made as efficiently as possible.

<img alt="The status view of avet while it encodes a film with four workers" src=".github/assets/status.avif">

</div>

> [!WARNING]
> avet is under heavy maintenance and has no stable release right now. The [`dev` release](https://github.com/ivenos/avet/releases/tag/dev) has AppImages of the current development version. Expect bugs and breaking changes.

## Features

- 🎬 Encodes with [SVT-AV1](https://github.com/AOMediaCodec/SVT-AV1), [SVT-AV1-HDR](https://github.com/juliobbv-p/svt-av1-hdr) or [SVT-AV1-Essential](https://github.com/nekotrix/SVT-AV1-Essential)
- 🎯 Target Quality support with [CVVDP](https://codeberg.org/Line-fr/Vship) (needs a GPU)
- 🌈 Keeps HDR10, HDR10+, HLG and Dolby Vision automatically
- 🎞️ Gives the video back the film grain it loses in the encode
- ✂️ Crops black bars and scales down
- 🔊 Audio and subtitles included: pick languages, convert audio, set track titles
- ⏯️ Continues an interrupted video where it stopped

## Installation

avet runs on Linux with an x86-64 or ARM64 processor. Download the AppImage from the [latest release](https://github.com/ivenos/avet/releases/latest) into an empty folder and start it there in a terminal:

```bash
chmod +x avet-*.AppImage
./avet-*.AppImage
```

avet creates the folders `input` and `output` next to it and waits for videos. To use other folders, start it with `--input` and `--output`.

It needs glibc 2.39 or newer and FUSE. Without FUSE, run `./avet-*.AppImage --appimage-extract` once and use `squashfs-root/AppRun` in place of the AppImage.

## Usage

1. Create a folder in `input`, such as `input/movies`.
2. Save the settings for its videos in it as `encode.toml`:

   ```toml
   encoder = "svt-av1"

   [encoder_params]
   preset = 6
   crf    = 28
   ```

3. Copy videos into the folder.

avet writes each finished video to `output` as MKV and moves the original to `input/processed`. You can create as many folders as you like, each with its own `encode.toml`:

<p>
<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/folders-on-dark.svg">
  <img alt="input holds the folders movies and anime, each with an encode.toml and videos. The finished videos go to output, the originals to input/processed. Folders inside movies and anime are kept." src=".github/assets/folders-on-light.svg">
</picture>
</p>

The terminal shows the progress and lists what needs your attention, such as a video that failed. To see it from another terminal, run `./avet-*.AppImage status` in the same folder.

avet encodes one video after the other: the folders in `input` by name, and the videos in each by subfolder and name. It looks for new ones after each video, so the videos in a folder such as `input/0-next` come next.

`./avet-*.AppImage --once` ends when there is nothing left to encode, with exit code 1 if `input` still holds videos. This one turns the computer off afterwards, unless you stop avet with Ctrl+C:

```bash
./avet-*.AppImage --once; systemctl poweroff
```

Press Ctrl+C once to stop after the current video, or twice to stop at once. On the next start, avet continues where it stopped.

## Configuration

[encode.example.toml](docs/encode.example.toml) lists every setting of an `encode.toml` with its default and a short explanation. Copy it into your folder and change what you need.

Editors with [Even Better TOML](https://taplo.tamasfe.dev) or [Tombi](https://tombi-toml.github.io/tombi/) suggest and check the settings while you type.

## Documentation

- [Configuration](docs/configuration.md): the settings in detail
- [Troubleshooting](docs/troubleshooting.md): what to do when a video is skipped or fails
- [Track titles](docs/track-titles.md): new titles for the tracks of finished videos
- [Docker](docs/docker.md): running avet as a Docker image
- [Environment variables](docs/environment-variables.md): other folders, notifications, a command after each video and the log
- [Architecture](docs/architecture/README.md): how avet works, its goals and its decisions
- [Contributing](CONTRIBUTING.md): how to contribute and how the project is maintained

## License

Copyright © Iven Schlösser. avet is free software, licensed under the [GNU Affero General Public License v3.0 only](LICENSE). You may use, modify and redistribute it. Anyone who distributes a modified version or lets others use it over a network must make its source code available under the same license.

The avet name and logo are not covered by this license. You may pass them on with unmodified copies of avet. If you release a modified version, give it its own name and logo.

The AppImage ships [FFmpeg](https://ffmpeg.org), [MKVToolNix](https://mkvtoolnix.download), the SVT-AV1 encoders and other software, each under its own license. The license texts are in its folders `usr/share/licenses/` and `usr/share/doc/`.

avet is not affiliated with or endorsed by any of them, Dolby Laboratories or HDR10+ Technologies. "Dolby Vision" is a trademark of Dolby Laboratories Licensing Corporation, "HDR10+" is a trademark of HDR10+ Technologies, LLC.
