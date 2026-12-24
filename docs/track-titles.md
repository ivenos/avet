# Track titles

`avet retitle` gives the audio and subtitle tracks of finished videos new titles, from the `title` settings of an `encode.toml`:

```bash
./avet-*.AppImage retitle --profile input/movies "output/The Movie (2021).mkv"          # lists the new titles
./avet-*.AppImage retitle --profile input/movies --apply "output/The Movie (2021).mkv"  # writes them
```

- `--profile` takes the folder with the `encode.toml`. Without it, avet uses `{format} {channels} ({codec} {codec_channels}, {flags})` for audio and `{format} ({flags})` for subtitles.
- It takes MKV files and folders, and goes through folders with all their subfolders. The videos of every profile land in `output`, so give it only the files or folders of the profile you name.
- `--apply` changes only the titles, in place, without a remux.
- For a track that avet encoded, `{format}` and `{channels}` come from the title it has, such as `DD+ 5.1 (Opus)`.
- `{title}` is the title the track has now. A template with `{title}` next to other placeholders makes it longer with every `--apply`.

[Docker](docker.md#commands) has the same commands for the image. [Configuration](configuration.md#audio) explains the placeholders.
