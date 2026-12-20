<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/avet-logo-on-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset=".github/assets/avet-logo-on-light.svg">
  <img alt="avet" src=".github/assets/avet-logo-auto.svg" width="50%">
</picture>

<a href="https://hub.docker.com/r/ivenos/avet"><picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/docker/pulls/ivenos/avet.svg?variant=outline&amp;mode=dark&amp;logo=docker&amp;logoColor=2496ED"><img alt="Docker Pulls" src="https://shieldcn.dev/docker/pulls/ivenos/avet.svg?variant=outline&amp;mode=light&amp;logo=docker&amp;logoColor=2496ED"></picture></a>
<a href="https://github.com/ivenos/avet/releases"><picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/github/downloads/ivenos/avet.svg?variant=outline&amp;mode=dark&amp;logo=data%3Aimage%2Fsvg%2Bxml%3Bbase64%2CPHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAyNCAyNCIgZmlsbD0ibm9uZSIgc3Ryb2tlPSJjdXJyZW50Q29sb3IiIHN0cm9rZS13aWR0aD0iMiIgc3Ryb2tlLWxpbmVjYXA9InJvdW5kIiBzdHJva2UtbGluZWpvaW49InJvdW5kIj48cGF0aCBkPSJNMjEgMTV2NGEyIDIgMCAwIDEtMiAySDVhMiAyIDAgMCAxLTItMnYtNCIvPjxwYXRoIGQ9Im03IDEwIDUgNSA1LTUiLz48cGF0aCBkPSJNMTIgMTVWMyIvPjwvc3ZnPg%3D%3D&amp;logoColor=3FB950"><img alt="Downloads" src="https://shieldcn.dev/github/downloads/ivenos/avet.svg?variant=outline&amp;mode=light&amp;logo=data%3Aimage%2Fsvg%2Bxml%3Bbase64%2CPHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAyNCAyNCIgZmlsbD0ibm9uZSIgc3Ryb2tlPSJjdXJyZW50Q29sb3IiIHN0cm9rZS13aWR0aD0iMiIgc3Ryb2tlLWxpbmVjYXA9InJvdW5kIiBzdHJva2UtbGluZWpvaW49InJvdW5kIj48cGF0aCBkPSJNMjEgMTV2NGEyIDIgMCAwIDEtMiAySDVhMiAyIDAgMCAxLTItMnYtNCIvPjxwYXRoIGQ9Im03IDEwIDUgNSA1LTUiLz48cGF0aCBkPSJNMTIgMTVWMyIvPjwvc3ZnPg%3D%3D&amp;logoColor=1A7F37"></picture></a>
<a href="https://github.com/sponsors/ivenos"><picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/badge/Sponsor.svg?variant=outline&amp;mode=dark&amp;logo=githubsponsors&amp;logoColor=DB61A2"><img alt="Sponsor" src="https://shieldcn.dev/badge/Sponsor.svg?variant=outline&amp;mode=light&amp;logo=githubsponsors&amp;logoColor=BF3989"></picture></a>

avet watches a folder and automatically turns every video in it into AV1. Audio, subtitles, chapters and HDR are carried over, and each folder directly inside the watched folder can have its own settings.

<img alt="The status view of avet while it encodes a film with four workers" src=".github/assets/status.avif">

</div>

---

> [!WARNING]
> avet is under heavy maintenance and has no releases right now. The current state of development is only available as the Docker image `ivenos/avet:dev`. It's rebuilt with every commit to `main`, so expect bugs and breaking changes.

## Features

- [SVT-AV1](https://github.com/AOMediaCodec/SVT-AV1), [SVT-AV1-HDR](https://github.com/juliobbv-p/svt-av1-hdr) or [SVT-AV1-Essential](https://github.com/nekotrix/SVT-AV1-Essential) per profile
- Resumes from the last finished chunk after a restart
- Target quality: a CRF per chunk from a [CVVDP](https://codeberg.org/Line-fr/Vship) score, with optional [CAMBI](https://github.com/Netflix/vmaf/blob/master/resource/doc/cambi.md) banding limits (GPU required)
- HDR10, HLG, HDR10+ and Dolby Vision profiles 7 and 8
- Automatic crop, downscale and keyframe interval
- Per-track audio and subtitle rules with language filters

## Installation

avet comes as a Docker image. How to set it up with [Docker Compose](https://docs.docker.com/compose/), on a host with SELinux and with a GPU is described in [docs/docker.md](docs/docker.md).

## Usage

1. Create a folder in `input/`, such as `input/movies/`, with an `encode.toml` as described under [Configuration](#configuration).
2. Copy videos into it.
3. avet writes each video to `output/` as MKV and moves the source to `input/processed/`.

Every folder directly in `input/` with an `encode.toml` is a profile. An `encode.toml` in a folder inside a profile is ignored with a warning. Folders inside a profile are kept in `output/` and `processed/`.

```
input/
├── movies/
│   ├── encode.toml
│   └── The Movie (2021).mkv
├── anime/
│   ├── encode.toml
│   └── The Show/
│       └── Season 1/
│           └── Episode 01.mkv
└── processed/

output/
├── The Movie (2021).mkv
└── The Show/
    └── Season 1/
        └── Episode 01.mkv
```

- avet reads `mkv`, `mp4`, `mov`, `avi`, `ts`, `m2ts`, `mts`, `m2t`, `flv`, `webm` and `m4v`. A video in another container, such as `mpg` or `vob`, is skipped with a warning.
- A stopped encode resumes from its last finished chunk.
- A video that fails for good gets `.avet_<name>/.failed` next to its output file and waits until you change `encode.toml` or delete that file.

`avet status` shows what avet is doing: the file it encodes with its progress, every worker, the next five files with the number of the others that wait, and the last five files finished.

- The view redraws until `q` or Ctrl+C. With its output piped or redirected, it prints the current state once.
- It reads the `OUTPUT_DIR` of the running avet.
- avet started in a terminal shows this view itself, below its log lines. `STATUS_VIEW=0` turns that off.

`avet retitle` gives the audio and subtitle tracks of finished files new titles from the `title` templates of a profile:

```bash
avet retitle --profile input/movies "output/The Movie (2021).mkv"          # lists the new titles
avet retitle --profile input/movies --apply "output/The Movie (2021).mkv"  # writes them
```

- It takes files and folders, and goes through folders with all their subfolders. The output of every profile lands in `output/`, so give it only the files or folders of the profile you name.
- Without `--profile`, it uses `{format} {channels} ({codec} {codec_channels}, {flags})` for audio and `{format} ({flags})` for subtitles.
- `--apply` changes only the titles, in place, without a remux.

How to run both commands in Docker is described in [docs/docker.md](docs/docker.md#commands).

How avet handles tracks, colors, failures, file names and signals is described in [docs/processing.md](docs/processing.md).

## Environment variables

| Variable | Default | Description |
|---|---|---|
| `INPUT_DIR` | `./input` | Input directory |
| `OUTPUT_DIR` | `./output` | Output directory, not inside `INPUT_DIR` |
| `POLL_INTERVAL` | `60` | Seconds between scans |
| `RUST_LOG` | `info` | Log level. `info` logs what avet finds and decides for each file, warnings, a progress line every 5 minutes and the result. `avet=debug` adds every step and every probe |
| `STATUS_VIEW` | `1` | `1` shows the status view when avet is started in a terminal, `0` keeps the plain log |
| `NOTIFY_URL` | - | Address of an [Apprise API](https://github.com/caronc/apprise-api), such as `http://apprise:8000/notify/avet`. avet sends it a message when a file is done or gets `.failed`, and logs a warning when that fails |
| `LOG_NAME_LENGTH` | - | Cuts the file name in brackets in front of each log line to this many characters, e.g. `30`. The line that starts a job also shows the full path |

## Configuration

With the `#:schema` line at the top, editors with [Even Better TOML](https://taplo.tamasfe.dev) or [Tombi](https://tombi-toml.github.io/tombi/) suggest and check the keys.

```toml
#:schema https://raw.githubusercontent.com/ivenos/avet/main/docs/encode.schema.json
encoder = "svt-av1"

[encoder_params]
preset = 6
crf    = 28

[avet]
crop      = true
keyint    = true
scale     = 1080
bit_depth = 10

[audio]
mode               = "encode"
codec              = "libopus"
bitrate            = { stereo = "192k", "5.1" = "320k", "7.1" = "512k", default = "192k" }
language_whitelist = ["eng"]

[audio.lossless]
codec   = "flac"
options = { compression_level = 12 }

[subtitles]
language_whitelist = ["eng", "jpn"]
```

Every key is described in [docs/configuration.md](docs/configuration.md).

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) explains how to contribute and how the project is maintained.

## License

Copyright © Iven Schlösser. avet is free software, licensed under the [GNU General Public License v3.0 only](LICENSE). You may use, modify and redistribute it. Anyone distributing a modified version must release it under the same license and make its source code available.

The Docker image bundles third-party software, each under its own license:

- [SVT-AV1](https://github.com/AOMediaCodec/SVT-AV1), [SVT-AV1-HDR](https://github.com/juliobbv-p/svt-av1-hdr) and [SVT-AV1-Essential](https://github.com/nekotrix/SVT-AV1-Essential): BSD 3-Clause Clear License with the Alliance for Open Media Patent License 1.0
- [FFmpeg](https://ffmpeg.org): GPL-2.0-or-later, and LGPL-2.1-or-later in the build FFVship uses
- [FFMS2](https://github.com/FFMS/ffms2): MIT as source, GPL as a binary built against FFmpeg
- [av-scenechange](https://github.com/rust-av/av-scenechange): MIT, BSD-2-Clause and ISC
- [Vship](https://codeberg.org/Line-fr/Vship): MIT NON-AI License
- [libvmaf](https://github.com/Netflix/vmaf): BSD-2-Clause-Patent
- [MKVToolNix](https://mkvtoolnix.download): GPL-2.0-only

The license texts are in `usr/share/licenses/` and `usr/share/doc/`, under `/` in the image.

avet is not affiliated with or endorsed by any of them, Dolby Laboratories or HDR10+ Technologies. "Dolby Vision" is a trademark of Dolby Laboratories Licensing Corporation, "HDR10+" is a trademark of HDR10+ Technologies, LLC.
