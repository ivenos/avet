# Decisions

Reopen one of these with a case it gets wrong, not with a preference.

| ID | Decision |
|---|---|
| ADR-0001 | [Supported sources and setups](0001-supported-sources-and-setups.md) |
| ADR-0002 | Target quality needs a hardware GPU and has no CPU fallback. `AVET_SOFTWARE_GPU` is only for the test suites. |
| ADR-0003 | avet doesn't tune the encoder, its threads or the number of parallel chunks, even where a measurement shows a gain. Encoder settings beyond each encoder's own defaults are up to the user, in `[encoder_params]`. A default that an encoder picks only from a source it reads itself, such as `luminance-qp-bias = 0` for HDR in SVT-AV1-Essential, avet passes on. |
| ADR-0004 | Replaced by ADR-0013. ~~[FFMS2, not BestSource](0004-ffms2-not-bestsource.md)~~ |
| ADR-0005 | The Docker image and the AppImage build on Ubuntu 24.04, so both carry the same library versions. Both move to Ubuntu 26.04 together once common distributions such as Debian stable ship glibc 2.43, which the AppImage then requires. |
| ADR-0006 | Dolby Vision whose base layer is no picture on its own, such as profile 5, is refused, not converted to HDR10. |
| ADR-0007 | Scene detection decodes on the GPU through Vulkan, not CUDA, so a GPU of any vendor works. Without a GPU, or where it fails, it decodes on the CPU. |
| ADR-0008 | Target quality limits JOD from CVVDP and, if set, banding from CAMBI. avet adds no limit from another quality metric. |
| ADR-0009 | CVVDP scores SDR on a display in a dark room (10 lux, 1000000:1 contrast), as it does HDR, not on Vship's office display. |
| ADR-0010 | The size limit is per chunk, with `max_encoded_percent`. There's no size limit for the whole file. |
| ADR-0011 | There's no dry run that estimates size, time or JOD before the encode. |
| ADR-0012 | A profile can't add ffmpeg filters of its own, such as denoising or sharpening. |
| ADR-0013 | [Own source reader based on FFMS2](0013-own-source-reader-based-on-ffms2.md) |
