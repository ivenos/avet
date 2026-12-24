# Troubleshooting

The log names the reason when avet skips a video or can't encode it.

## avet doesn't start on a video

- The video has to be in a folder inside `input` that has an `encode.toml`. avet skips videos directly in `input` and files whose name starts with a dot.
- avet reads `mkv`, `mp4`, `mov`, `avi`, `ts`, `m2ts`, `mts`, `m2t`, `flv`, `webm` and `m4v`.
- avet waits until a video is copied completely.
- If `output` already has a video with this name, avet skips the new one. If two videos differ only in their ending, such as `film.mkv` and `film.mp4`, both wait until you rename one.

## A video failed

avet puts a file named `.failed` into the folder `.avet_<name>` in `output` and goes on with the next video. It tries the video again once you change the `encode.toml` or delete `.failed`.

avet refuses videos it would encode wrong, such as those with 4:2:2 or 4:4:4 color, full range, rotation or more than 60 frames per second. [Supported sources](architecture/supported-sources-and-setups.md) lists what works. For color, range and rotation, [ffmpeg](https://ffmpeg.org) makes a lossless copy that avet reads:

```bash
ffmpeg -i in.mov -vf scale=out_range=tv,format=yuv420p10le -c:v ffv1 -c:a copy out.mkv
```

## Encode a video from scratch

Stop avet and delete the folder `.avet_<name>` in `output`. If the video is finished already, delete it there too and move the original from `input/processed` back into its folder.

## avet doesn't start

- avet needs write access to `input` and `output`.
- `output` can't be inside `input`.
- If another avet uses the same folders, the second one waits until the first one stops.
