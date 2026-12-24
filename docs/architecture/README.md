# Architecture

avet scans the input folder in a loop and encodes one video at a time. It splits the video into chunks at scene cuts and encodes several of them in parallel, each with its own CRF if target quality is on. It then joins the chunks with the audio, subtitles and chapters into an MKV. Finished chunks stay in a work folder next to the output, so avet goes on from there after a restart.

## Goals

- avet encodes films, episodes and other videos from discs and the web: remuxes, web downloads and existing encodes.
- It supports a defined set of sources and setups, listed in [Supported sources and setups](supported-sources-and-setups.md).

## Non-goals

- Other sources, such as phone videos, TV recordings or studio formats.
- Other setups, such as Docker Desktop on macOS or Windows.

## Decisions

To reopen a decision, describe a concrete case where it causes a problem. Preferring another solution isn't enough.

- Target quality needs a hardware GPU and has no CPU fallback. `AVET_SOFTWARE_GPU` is only for the test suites.
- avet doesn't tune the encoder, its threads or the number of parallel chunks, even where a measurement shows a gain. Encoder settings beyond each encoder's own defaults are up to the user, in `[encoder_params]`. A default that an encoder picks only from a source it reads itself, such as `luminance-qp-bias = 0` for HDR in SVT-AV1-Essential, avet passes on.
- [avet reads sources with its own code based on FFMS2, not with BestSource](source-reader.md).
- The Docker image and the AppImage build on Ubuntu 24.04, so both carry the same library versions. Both move to Ubuntu 26.04 together once common distributions such as Debian stable ship glibc 2.43, which the AppImage then requires.
- Dolby Vision whose base layer is no picture on its own, such as profile 5, is refused, not converted to HDR10.
- Scene detection decodes on the GPU through Vulkan, not CUDA, so a GPU of any vendor works. Without a GPU, or where it fails, it decodes on the CPU.
- Target quality limits JOD from CVVDP and, if set, banding from CAMBI. avet adds no limit from another quality metric.
- CVVDP scores SDR on a display in a dark room (10 lux, 1000000:1 contrast), as it does HDR, not on Vship's office display.
- The size limit is per chunk, with `max_encoded_percent`. There's no size limit for the whole file.
- [avet measures the lost film grain and writes the synthesis itself, not with regrain or the encoder](film-grain.md).
- There's no dry run that estimates size, time or JOD before the encode.
- A profile can't add ffmpeg filters of its own, such as denoising or sharpening.
