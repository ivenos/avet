# Configuration

Every profile folder in `input/` holds an `encode.toml`. Unknown keys are rejected.

## `encoder`

| Key | Default | Values | Description |
|---|---|---|---|
| `encoder` | - | `"svt-av1"`, `"svt-av1-hdr"`, `"svt-av1-essential"` | The video encoder. Not needed with `avet.video = "copy"` |

## `[encoder_params]`

Every key goes to the encoder as `--key value`, booleans as `1` or `0`.

| Key | Default | Values | Description |
|---|---|---|---|
| `crf` | - | a number | Also the first probe of `[target_quality]` |
| color keys | - | numeric code, e.g. `9` for BT.2020 | Replace the color description avet reads from the source |

- The color keys are `color-primaries`, `transfer-characteristics`, `matrix-coefficients`, `color-range` and `chroma-sample-position`.
- avet runs one chunk per `lp` CPU cores at once, `6` when unset, as far as free RAM allows, and always at least one. A container's CPU and memory limits count.
- With `svt-av1-essential`, `luminance-qp-bias` defaults to `0` for PQ, HLG and sources with mastering display data.
- With `svt-av1` and `svt-av1-essential`, `chroma-u-ac-qindex-offset` and `chroma-u-dc-qindex-offset` must equal their `chroma-v` counterparts, and `luma-y-dc-qindex-offset` must be `0`.
- `skip`, `frames` and `pass` are refused, because avet encodes a video in chunks, each in one pass.
- `[target_quality]` does not work with `tbr`, `cqp`, an `rc` other than `0`, SVT-AV1-Essential's `quality` and `zones`, `film-grain-denoise = 1`, or the color keys except `chroma-sample-position`.

## `[avet]`

| Key | Default | Values | Description |
|---|---|---|---|
| `video` | `"encode"` | `"encode"`, `"copy"` | `"copy"` keeps the video and processes only audio and subtitles |
| `crop` | `false` | `true`, `false` | Remove black bars |
| `scale` | - | `64` and up | Maximum output size as a 16:9 frame of this height, such as `1080` for 1920x1080 |
| `bit_depth` | - | `8`, `10` | Encoder input bit depth. Unset keeps the source depth, at most 10 |
| `film_grain` | `false` | `true`, `false` | Give the video back the film grain it loses in the encode |
| `keyint` | `false` | `true`, `false` | Keyframe about every 5 s |
| `dv` | `true` | `true`, `false` | Keep Dolby Vision, as AV1 profile 10 |
| `keep_temp` | `false` | `true`, `false` | Keep `.avet_<name>/` after a finished encode |
| `provenance` | `false` | `true`, `false` | Write how avet made each track it encodes into the track's tags |
| `strip` | `[]` | `"title"`, `"tags"`, `"attachments"` | Leave out the source's title, global tags or attachments |
| `copy_codecs` | `[]` | `"av1"`, `"hevc"`, `"h264"`, `"vp9"`, `"vp8"`, `"vc1"`, `"mpeg2video"`, `"mpeg4"` | Copy videos in these codecs instead of encoding them |
| `notify` | `["done", "failed"]` | `"done"`, `"failed"`, `"queue"` | Messages to `NOTIFY_URL`: one per finished video, one per failed video, one for all videos when the queue is empty |

- Only the first video track is encoded.
- Interlaced video is deinterlaced at its frame rate. HEVC that has each field as a picture of its own is refused: join the fields with ffmpeg's `weave` filter first.
- `crop` cuts off small text and logos inside the black bars, such as burned-in subtitles.
- `scale` keeps the aspect ratio. With `1080`, a 2.40:1 film becomes 1920x800 and a 4:3 film 1440x1080.
- For anamorphic video, `scale` counts the width a player shows.
- Larger sources are scaled down with Lanczos.
- `film_grain` compares each encoded chunk with the source and stores the lost grain as AV1 film grain synthesis, which the player adds. It takes about 13 MB per hour of video.
- `film_grain` works with all three encoders, but not with `film-grain`, `fgs-table`, `noise` or `photon-noise` in `[encoder_params]`.
- An AV1 source with film grain synthesis keeps its own unless `scale` makes it smaller.
- `keyint` in `[encoder_params]` wins over `keyint`.
- Dolby Vision is kept from HEVC sources only, and not with `bit_depth = 8`. Profile 7 is converted to 8.1.
- Without Dolby Vision, its base layer is kept, usually HDR10.
- Dolby Vision whose base layer is no picture on its own, such as profile 5, is refused.
- Dolby Vision in a separate video stream, as on a UHD Blu-ray, is not carried: only the base layer is encoded, and the log warns unless `dv = false`.
- `svt-av1-essential` always gets 10-bit input and does not work with `bit_depth = 8`.
- With `video = "copy"`, a file fails if [mkvmerge](https://mkvtoolnix.download) cannot carry its video over, such as MJPEG in MP4 or FFV1 in MOV.
- A video that `copy_codecs` keeps gets no `crop` or `scale` and needs no GPU. Its audio and subtitles are processed as usual.
- The `"queue"` message lists the videos with their total size before and after. avet sends it when no video of any profile is left to encode, or when it stops.
- avet checks the `encode.toml`, the names of the audio encoders and `[encoder_params]` before the first video. If it finds an error, the videos of this profile wait until it's fixed, and one message goes out for all of them.
- A video that keeps failing for a passing reason, such as a full disk, is only in the `"queue"` message.
- `[]` turns the messages for this profile off.
- `provenance` writes the Matroska tags `ENCODER`, `ENCODER_SETTINGS` and `SOURCE`, and `QUALITY` with `[target_quality]`. Copied tracks get none.
- `ENCODER` names avet's version and the encoder with its version, such as `SVT-AV1 v4.3.1` or `libopus 1.4`. `SOURCE` holds the source's format and file name.
- `strip` only leaves out what comes from the source. Track names from `title` templates and the tags of `provenance` stay.
- `"tags"` leaves out the global tags, such as the comment of an MP4. The track tags of the source are never kept.
- `"attachments"` keeps the fonts while the output has an ASS or SSA subtitle track. A cover is an attachment, in an MP4 as well.

## `[audio]`

| Key | Default | Values | Description |
|---|---|---|---|
| `mode` | `"copy"` | `"copy"`, `"encode"` | Copy or re-encode each track |
| `codec` | - | [ffmpeg](https://ffmpeg.org) encoder, e.g. `"libopus"` | Required for `"encode"` |
| `bitrate` | - | `"192k"`, or a table per layout | Required for lossy codecs |
| `max_channels` | - | `"mono"`, `"stereo"`, `"5.1"`, `"7.1"` | Mix encoded tracks with more channels down to this layout |
| `options` | `{}` | table, e.g. `{ compression_level = 12 }` | Extra per-track encoder options |
| `language_whitelist` | `[]` | ISO 639-2 codes, e.g. `["eng"]` | Keep only these languages. Empty keeps all |
| `leave_out` | `[]` | `"commentary"`, `"audio-description"` | Leave out these tracks |
| `title` | - | text with placeholders, e.g. `"{format} {channels} ({codec})"` | Title of every audio track. Unset keeps the source title |

- A `bitrate` table takes `mono`, `stereo`, `3.0`, `quad`, `5.0`, `5.1`, `6.1`, `7.1` and `default`. A layout missing without `default` gets the encoder's own bitrate.
- A `bitrate` table goes by the layout written.
- The whitelist matches both spellings (`deu` and `ger`). Tracks without a language or tagged `und` are always kept. The log names each track it leaves out.
- A whitelist that matches no audio track keeps all of them, with a warning.
- `leave_out` finds the tracks like `{flags}`. It applies before the whitelist, and the log names each track it leaves out. If it matches every audio track, all of them are kept, with a warning.
- If the default audio track is left out, the first one kept becomes the default.
- `max_channels` doesn't change copied tracks or tracks with fewer channels.
- Language tags keep their region and script, such as `pt-BR` or `zh-Hant`.
- Without `title`, re-encoded tracks get the codec added to their title, e.g. `English 5.1 (Opus)`.
- `title` takes `{format}`, `{channels}`, `{codec}`, `{codec_channels}`, `{flags}` and `{title}`.
- `{format}` is the source format, such as `Dolby Digital Plus Atmos`, `DTS-HD Master Audio` or `HE-AAC`.
- `{channels}` is the source layout, such as `2.0`, `5.1` or `7.1.4`.
- `{codec}` is the codec avet encodes to, such as `Opus`. It is empty for a copied track.
- `{codec_channels}` is the layout written, such as `5.1` for a 7.1 track encoded to E-AC-3. It is empty for a copied track and for an unchanged layout.
- `{flags}` lists `Commentary` and `Audio Description`. They come from the track's flags or from words such as commentary and description in its title, also in German, French, Spanish and Italian. A title such as "No commentary" doesn't count.
- `{title}` is the source title without the codec an earlier encode added.
- A group in parentheses that comes out empty is left out with the space before it. `{format} {channels} ({codec})` gives `Dolby Digital Plus 5.1` for a copied track and `Dolby Digital Plus 5.1 (Opus)` for an encoded one.
- Empty items of a comma list in parentheses are left out.
- A title that is only a group in parentheses loses them: `{title} ({codec})` gives `Opus` for a source without a title.
- A title that comes out empty removes the track's title.
- Copied Blu-ray LPCM is stored as PCM.
- Copied audio that Matroska has no codec ID for is stored as PCM.
- A track ffmpeg can neither copy into Matroska nor decode, such as AC-4, is left out with a warning.
- A track without a sample rate or channel count in the first 1 GB or 5 minutes of the file, such as one an M2TS announces but never sends, is left out with a warning.
- A track that changes its channel layout midway is encoded in the widest layout found at 40 points spread over it. A short stretch in a wider layout that falls between them, such as a trailer, is mixed down.
- Opus takes a layout it has no mapping for, such as 2.1, as the next larger one, here 5.1, with that bitrate. Wider layouts such as 7.1(wide) are mixed down to the Opus layout with as many channels, here 7.1.
- Encoders other than Opus get their layout from ffmpeg. ffmpeg mixes 7.1 down to 5.1 for AC-3 and E-AC-3 and to stereo for MP3. The mix keeps the level of the source, and a limiter lowers the peaks that would clip.
- Encoding a track with more than 8 channels fails the file. `mode = "copy"` in `[audio.codec_rules]` keeps such a track.

## `[audio.lossless]` and `[audio.codec_rules]`

| Key | Default | Values | Description |
|---|---|---|---|
| `mode`, `codec`, `bitrate`, `max_channels`, `options` | from `[audio]` | as in `[audio]` | Override `[audio]` for these tracks |

- `[audio.lossless]` applies to tracks with a lossless source, `dts` only as DTS-HD MA.
- `[audio.codec_rules]` applies by source codec as [ffprobe](https://ffmpeg.org/ffprobe.html) names it, and wins over `[audio.lossless]`.
- A key in `[audio.codec_rules]` can also be a source format in the spelling of `{format}`, such as `"Dolby TrueHD Atmos"` or `"DTS:X"`. A format key wins over a codec key.
- A non-empty `options` replaces the one from `[audio]`.
- `max_channels = "7.1"` lifts a limit set in `[audio]`.
- FLAC stores floating-point PCM as 24-bit integers.

```toml
[audio.codec_rules]
opus = { mode = "copy" }
eac3 = { mode = "encode", codec = "libopus", bitrate = "192k" }
"Dolby Digital Plus Atmos" = { mode = "copy" }
```

## `[subtitles]`

| Key | Default | Values | Description |
|---|---|---|---|
| `mode` | `"copy"` | `"copy"`, `"strip"` | Keep or drop subtitle tracks |
| `language_whitelist` | `[]` | as in `[audio]` | Keep only these languages. Empty keeps all |
| `leave_out` | `[]` | `"commentary"` | Leave out these tracks |
| `title` | - | text with placeholders, e.g. `"{format} ({flags})"` | Title of every subtitle track. Unset keeps the source title |

- A whitelist that matches no subtitle track leaves all of them out, with a warning.
- Chapters are always kept.
- MP4 text subtitles become SRT. Tracks Matroska cannot hold, such as TTML, are skipped.
- Closed captions inside the video stream (CEA-608) become an SRT track marked for the hearing impaired, since the AV1 encode drops them. With `video = "copy"` they stay in the video. `mode = "strip"` drops them, and the whitelist keeps them, as they have no language.
- ffmpeg's caption decoder shows roll-up and paint-on captions one line early, the first one from the start of the video. It takes the first caption channel and mixes the second into it. The third and fourth are lost.
- `title` takes `{format}`, `{flags}` and `{title}`, with the rules of `[audio]`.
- `{format}` is the format written, such as `SRT`, `ASS`, `PGS` or `VobSub`.
- `{flags}` lists `Forced`, `SDH` and `Commentary`. They come from the track's flags or from the words forced, SDH, CC and commentary in its title, commentary also in German, French, Spanish and Italian.
- `leave_out` finds the tracks like `{flags}`.

## `[scene_detection]`

| Key | Default | Values | Description |
|---|---|---|---|
| `min_scene_len` | `24` | `1` and up | Minimum distance between scene cuts in frames |
| `extra_split_sec` | `10` | `0` and up | Maximum chunk length in seconds, `0` disables |
| `extra_split` | `0` | `0`, or `24` and up | Maximum chunk length in frames, `0` disables |
| `speed` | `"standard"` | `"standard"`, `"fast"` | `"fast"` trades accuracy for speed |
| `downscale_height` | - | `64` and up | Detect scenes on a copy scaled to this height |

- avet splits the video into chunks at the scene cuts that [av-scenechange](https://github.com/rust-av/av-scenechange) finds.
- Scene detection decodes the video on a GPU through Vulkan if there is one.
- The GPU decodes HEVC, AV1 and VP9 in 8 or 10-bit 4:2:0, an Intel GPU only HEVC and VP9.
- Interlaced video, other video and video the GPU fails on are decoded on the CPU.
- `extra_split_sec` counts as at least 24 frames, and is off when it comes to less than half a frame.
- `extra_split` overrides `extra_split_sec`.

## `[target_quality]`

Replaces the fixed `crf`: avet probes each chunk at a few CRF values and encodes at the highest one that still holds `jod`. [CVVDP](https://codeberg.org/Line-fr/Vship) scores in JOD from 0 to 10, where 10 means no visible difference from the source.

```toml
[target_quality]
jod = 9.5
```

| Key | Default | Values | Description |
|---|---|---|---|
| `jod` | - | above `0`, below `10` | Minimum CVVDP score per chunk (required) |
| `min_crf` | `1` | `1` and up, below `max_crf` | Lowest CRF to try |
| `max_crf` | `70` | above `min_crf`, up to `70` | Highest CRF to try. With `svt-av1` up to preset 5 it's at most `57` unless `min_crf` is `57` or more, so that all chunks have the same superblock size |
| `min_probes` | `2` | `2` and up | Probes before `tolerance` may stop the search |
| `max_probes` | `7` | `min_probes` and up | Maximum probes per chunk |
| `tolerance` | `0.05` | `0` and up | Stop once a probe is at most this far above `jod` |
| `probe_preset` | `13` | `0` to `13` | Encoder preset for probes |
| `max_encoded_percent` | `90` | above `0` | Maximum chunk size, in percent of the source's bytes for that chunk |
| `max_cambi` | - | `0` and up | Maximum [CAMBI](https://github.com/Netflix/vmaf/blob/master/resource/doc/cambi.md) of the encode |
| `max_cambi_diff` | - | `0` and up | Maximum CAMBI the encode may add to its input |

- Needs a GPU and `avet.video = "encode"`. Scored against the picture after `avet.scale`.
- JOD and CAMBI are measured without synthesized film grain.
- `max_encoded_percent` wins over `jod`: a chunk that would grow past it gets a higher CRF and a warning.
- The size limit uses the probes' sizes. A finished chunk that still comes out larger is logged too. Without readable packet sizes in the source, the limit is off.
- CAMBI is `0` without banding. Netflix places slightly annoying banding at around `5`.
- `max_cambi` counts banding the source already has, `max_cambi_diff` does not. Both use the 95th percentile of a chunk's frames.
- `max_cambi` and `max_cambi_diff` are left out when both sides of the encoded picture are below 216 pixels. libvmaf has no CAMBI for that size.
- A finished chunk is scored again, unless it is deinterlaced and not scaled. The `done` line gives the lowest score, and a chunk under `jod` although its probe held it gets a warning.
- SVT-AV1 runs presets 12 and 13 as 11, so at the default `probe_preset` a chunk encoded with a lower `preset` can score several tenths of a JOD above its probe at the same CRF and come out larger than the probe, with `svt-av1-hdr` up to 90% larger. A `probe_preset` close to `preset` keeps them together.
- A measurement during which FFVship crashes runs once more.
- If no probe holds every limit, the chunk uses the probe with the highest JOD under `max_encoded_percent`, or the smallest probe if none is under it.
