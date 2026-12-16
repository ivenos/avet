# Decisions

Reopen one of these with a case it gets wrong, not with a preference.

| ID | Decision | Date | Source |
|---|---|---|---|
| ADR-0001 | Target quality needs a hardware GPU and has no CPU fallback. `AVET_SOFTWARE_GPU` is only for the test suites. | 2026-11-30 | |
| ADR-0002 | avet doesn't tune the encoder, its threads or the number of parallel chunks, even where a measurement shows a gain. Encoder settings beyond each encoder's own defaults are up to the user, in `[encoder_params]`. A default that an encoder picks only from a source it reads itself, such as `luminance-qp-bias = 0` for HDR in SVT-AV1-Essential, avet passes on. | 2026-12-06 | |
| ADR-0003 | [FFMS2, not BestSource](0003-ffms2-not-bestsource.md) | 2026-12-09 | |
| ADR-0004 | The Docker image and the AppImage build on Ubuntu 24.04, so both carry the same library versions. Both move to Ubuntu 26.04 together once common distributions such as Debian stable ship glibc 2.43, which the AppImage then requires. | 2026-12-09 | |
| ADR-0005 | Dolby Vision whose base layer is no picture on its own, such as profile 5, is refused, not converted to HDR10. | 2026-12-09 | |
| ADR-0006 | Scene detection decodes on the GPU through Vulkan, not CUDA, so a GPU of any vendor works. Without a GPU, or where it fails, it decodes on the CPU. | 2026-12-16 | |
