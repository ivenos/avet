# Troubleshooting

The status view lists every video avet skips or can't encode under "needs attention", with the reason. The log names it too.

## avet doesn't start on a video

- The video has to be in a folder inside `input` that has an `encode.toml`. avet skips videos directly in `input` and files whose name starts with a dot.
- avet ignores an `encode.toml` in a subfolder of such a folder.
- avet reads `mkv`, `mp4`, `mov`, `avi`, `ts`, `m2ts`, `mts`, `m2t`, `flv`, `webm` and `m4v`.
- avet waits until a video is copied completely.
- If `output` already has a video with this name, avet skips the new one. If two videos differ only in their ending, such as `film.mkv` and `film.mp4`, or have the same name in two profile folders, both wait until you rename one.

## A video failed

avet puts a file named `.failed` into the folder `.avet_<name>` in `output` and goes on with the next video. It tries the video again once you change the `encode.toml` or delete `.failed`.

avet refuses videos it would encode wrong, such as those with 4:2:2 or 4:4:4 color, full range, rotation or more than 60 frames per second. [Supported sources](architecture/supported-sources-and-setups.md) lists what works. For color, range and rotation, [ffmpeg](https://ffmpeg.org) makes a lossless copy that avet reads:

```bash
ffmpeg -i in.mov -map 0:V -map "0:a?" -map "0:s?" -vf scale=out_range=tv,format=yuv420p10le -c:v ffv1 -c:a copy -c:s copy out.mkv
```

If an MP4 or MOV has subtitles, use `-c:s srt` instead of `-c:s copy`.

avet also refuses a TS or M2TS of several clips joined with a tool such as `cat`, because the sound would drift from the picture. A remux gives such a file continuous timestamps:

```bash
ffmpeg -i in.m2ts -map 0:V -map "0:a?" -map "0:s?" -c copy out.mkv
```

avet checks the `encode.toml` of every folder with videos when it starts and after each change. If avet or the encoder refuses a setting, no video of that folder starts until you fix it. The status view and the log name the setting. Wrong `options` in `[audio]` and settings that only some videos can't take show when a video starts, which then fails.

## Encode a video from scratch

Stop avet and delete the folder `.avet_<name>` in `output`. If the video is finished already, delete it there too and move the original from `input/processed` back into its folder.

## avet doesn't start

- avet needs write access to `input` and `output`.
- `output` can't be inside `input`.
- If another avet uses the same folders, the second one waits until the first one stops.
