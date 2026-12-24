# Supported sources and setups

avet supports a defined set of sources and setups.

Supported sources:

- Blu-ray, UHD Blu-ray and DVD remuxes
- Web downloads
- Existing encodes, also older AVI files

A supported source has the properties these sources have:

- 4:2:0 chroma at 8 or 10 bits, in limited range
- BT.601, BT.709 or BT.2020 colors, as SDR, HDR10, HLG, HDR10+ or Dolby Vision profile 7 or 8
- Up to 60 frames per second on average, counted as a player shows them, constant or variable, progressive or interlaced
- Soft telecine is encoded as film at 23.976 fps. Telecine in the picture counts as interlaced, and avet doesn't restore the film frames.
- Any frame size, also an odd one, with square or non-square pixels.
- No rotation or mirroring, and no crop set in the container
- Up to 8 channels per audio track, in a speaker layout and not as ambisonics. Dolby Atmos and DTS:X count by their channel bed.
- Cut with a stream copy at any point

Supported setups:

- The AppImage, or the Docker image under Docker or Podman, on a Linux host with x86-64 or ARM64, also with cgroup v1. Docker Desktop on macOS or Windows is another setup.
- Input and output folders on a local disk or a network share, each used by one avet. avet can write to the input folder.
- Profile folders and `processed/` as mounts of their own, and profile folders and videos as links
- Files copied in with any tool, a full disk, a restart or a stop at any time

A build from source is for development and tests.

For every other source or setup:

- A wrong result is not a bug. If a simple check can tell the source or setup, avet refuses it with a clear reason. Otherwise it is listed under [Known limits](#known-limits) or in the docs.
- What works today may stay. Code that only serves other sources or setups may be removed, with such a refusal in its place.
- Issues and pull requests for them are closed as not planned.
- Security issues count for every source and setup.

## Known limits

- avet looks for a change of the color matrix, range or transfer at the start and at 20, 50 and 80 % of a video. A change it doesn't see there, and any switch between SDR and HLG, leaves the whole output with the colors of the start.
- It looks for film grain in an AV1 source at the start and at every 10 % of its length. Grain in other parts is decoded into the picture.
- A text subtitle that ends before the first picture is dropped, and so is a bitmap subtitle that is gone by then.
- A copy that stalls is encoded as far as it got if the format has no length in its header, such as TS, FLV or an MKV written as a live recording.
- A download that reserves the full size on disk first and fills it out of order is not noticed as unfinished.
- An output folder inside a profile folder that is a link is not noticed, and avet takes its own output for new input.

## Rationale and alternatives

avet takes a video, such as a film or an episode, and writes it out the way its profile says: video, audio, subtitles, chapters and HDR. Every kind of source and setup avet handles adds code and tests, and every review checks it again.

The alternative is to handle every source FFmpeg reads in any setup, such as phone videos, TV recordings, studio formats or a folder mounted twice. avet handles a defined set instead, because it is made for films, episodes and other videos from discs and the web, and every other kind of source costs code, tests and review time for few users. This way reviews, tests and fixes go to the sources people encode, and avet can drop code and tests that only serve other sources.

## Drawbacks

- A source outside the list can come out wrong without a warning when no simple check tells it apart.
- Requests for other sources are declined.
