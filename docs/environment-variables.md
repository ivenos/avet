# Environment variables

avet runs without any of these.

| Variable | Default | Description |
|---|---|---|
| `INPUT_DIR` | `./input` | Folder with the videos |
| `OUTPUT_DIR` | `./output` | Folder for the finished videos, not inside `INPUT_DIR` |
| `POLL_INTERVAL` | `60` | Seconds between two looks for new videos |
| `NOTIFY_URL` | - | Address of an [Apprise API](https://github.com/caronc/apprise-api), such as `http://localhost:8000/notify/avet`. avet sends it a message when a video is done or has failed |
| `STATUS_VIEW` | `1` | `0` shows only the log in a terminal, without the progress |
| `RUST_LOG` | `info` | `avet=debug` logs every step |
| `LOG_NAME_LENGTH` | - | Cuts the file name in front of each log line to this many characters |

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
