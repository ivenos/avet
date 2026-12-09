<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/avet-logo-on-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset=".github/assets/avet-logo-on-light.svg">
  <img alt="avet" src=".github/assets/avet-logo-auto.svg" width="50%">
</picture>

<a href="https://hub.docker.com/r/ivenos/avet"><picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/docker/pulls/ivenos/avet.svg?variant=secondary&amp;mode=dark"><img alt="Docker Pulls" src="https://shieldcn.dev/docker/pulls/ivenos/avet.svg?variant=secondary&amp;mode=light"></picture></a>
<a href="LICENSE"><picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/badge/license-GPL_3.0.svg?variant=secondary&amp;mode=dark"><img alt="License" src="https://shieldcn.dev/badge/license-GPL_3.0.svg?variant=secondary&amp;mode=light"></picture></a>

avet watches a folder and automatically turns every video in it into AV1. Audio, subtitles, chapters and HDR are carried over, and each folder directly inside the watched folder can have its own settings.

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

```yaml
services:
  avet:
    image: ivenos/avet:dev
    user: "1000:1000"
    volumes:
      - ./input:/input
      - ./output:/output
    restart: unless-stopped
```

- Create `input/` and `output/` before the first start, owned by `user`. Docker creates missing ones owned by root.
- On a host with SELinux, such as Fedora or openSUSE, add `security_opt: [label=disable]`.
- `[target_quality]` needs a GPU. For Intel or AMD, add `devices: ["/dev/dri:/dev/dri"]` and `group_add` with the ID of the host's `render` group (`getent group render`).
- For an NVIDIA GPU, install the [NVIDIA Container Toolkit](https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html) and add `gpus: all`.
- `docker compose pull` gets the newest build.
- `docker compose stop` ends avet after 10 s, or after `stop_grace_period`.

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

- avet reads `mkv`, `mp4`, `mov`, `avi`, `ts`, `m2ts`, `flv`, `webm` and `m4v`.
- A stopped encode resumes from its last finished chunk.
- A video that fails for good gets `.avet_<name>/.failed` next to its output file and waits until you change `encode.toml` or delete that file.

`avet retitle` gives the audio and subtitle tracks of finished files new titles from the `title` templates of a profile:

```bash
docker compose run --rm avet retitle --profile /input/movies /output          # lists the new titles
docker compose run --rm avet retitle --profile /input/movies --apply /output  # writes them
```

- Without `--profile`, it uses `{format} {channels} ({codec})` for audio and `{format} ({flags})` for subtitles.
- `--apply` changes only the titles, in place, without a remux.

How avet handles tracks, colors, failures, file names and signals is described in [docs/processing.md](docs/processing.md).

## Environment variables

| Variable | Default | Description |
|---|---|---|
| `INPUT_DIR` | `./input`, `/input` in the image | Input directory |
| `OUTPUT_DIR` | `./output`, `/output` in the image | Output directory, not inside `INPUT_DIR` |
| `POLL_INTERVAL` | `60` | Seconds between scans |
| `RUST_LOG` | `info` | Log level, e.g. `avet=debug` |
| `LOG_NAME_LENGTH` | - | Cuts the file name in brackets in front of each log line to this many characters, e.g. `30`. The line that starts a job also shows the full path |

## Configuration

```toml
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
- [FFmpeg](https://ffmpeg.org): GPL-2.0-or-later
- [FFMS2](https://github.com/FFMS/ffms2): MIT as source, GPL as a binary built against FFmpeg
- [av-scenechange](https://github.com/rust-av/av-scenechange): MIT, BSD-2-Clause and ISC
- [Vship](https://codeberg.org/Line-fr/Vship): MIT NON-AI License
- [libvmaf](https://github.com/Netflix/vmaf): BSD-2-Clause-Patent
- [MKVToolNix](https://mkvtoolnix.download): GPL-2.0-only

The license texts are in `usr/share/licenses/` and `usr/share/doc/`, under `/` in the image.

avet is not affiliated with or endorsed by any of them, Dolby Laboratories or HDR10+ Technologies. "Dolby Vision" is a trademark of Dolby Laboratories Licensing Corporation, "HDR10+" is a trademark of HDR10+ Technologies, LLC.
