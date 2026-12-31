# Environment variables

avet runs without any of these.

| Variable | Default | Description |
|---|---|---|
| `INPUT_DIR` | `./input` | Folder with the videos |
| `OUTPUT_DIR` | `./output` | Folder for the finished videos, not inside `INPUT_DIR` |
| `POLL_INTERVAL` | `60` | Seconds between two looks for new videos |
| `NOTIFY_URL` | - | Address of an [Apprise API](https://github.com/caronc/apprise-api), such as `http://localhost:8000/notify/avet`. avet sends it a message when a video is done or has failed. [`notify`](configuration.md#avet) in an `encode.toml` picks the messages |
| `DONE_COMMAND` | - | Program that avet runs after each video that is done or has failed, see [below](#command-after-each-video) |
| `STATUS_VIEW` | `1` | `0` shows only the log in a terminal, without the progress |
| `RUST_LOG` | `info` | `avet=debug` logs every step |
| `LOG_NAME_LENGTH` | - | Cuts the file name in front of each log line to this many characters |

## Command after each video

`DONE_COMMAND` is the path of a program or an executable script, or the name of a program on `PATH`, without arguments. This one copies each finished video to another disk:

```sh
#!/bin/sh
if [ "$AVET_STATUS" = done ]; then
    cp "$AVET_OUTPUT" /mnt/videos/
fi
```

It gets these variables:

| Variable | Description |
|---|---|
| `AVET_STATUS` | `done` or `failed` |
| `AVET_SOURCE` | Path of the original, in `input/processed` if the video is done |
| `AVET_OUTPUT` | Path of the finished video. Empty if it failed |
| `AVET_PROFILE` | Name of the profile folder |
| `AVET_REASON` | Why the video failed. Empty if it's done |

- It runs once per video, after the original has moved to `input/processed`. The next video starts when it ends.
- A video that avet tries again on its own, such as after a full disk, hasn't failed yet.
- Its output goes to the log. If it fails, the video still counts as done.
- avet stops it after an hour.
- In Docker, it runs inside the container, and its paths are the ones there. Mount a script under `volumes`. The image has `bash`, but not `curl` or `wget`.

## AppImage

Put the variables in front of the command:

```bash
POLL_INTERVAL=30 NOTIFY_URL=http://localhost:8000/notify/avet ./avet-*.AppImage
```

For other folders, use the options `--input` and `--output`. They win over the variables. `status` needs the same `--output`:

```bash
./avet-*.AppImage --input /mnt/videos --output /mnt/av1
./avet-*.AppImage status --output /mnt/av1
```

## Docker

Add the variables to `compose.yaml`:

```yaml
    environment:
      POLL_INTERVAL: 30
```

For other folders, change the paths under `volumes`. In the image, `INPUT_DIR` is `/input`, `OUTPUT_DIR` is `/output` and `STATUS_VIEW` is `0`.
