# Decisions

Reopen one of these with a case it gets wrong, not with a preference.

| ID | Decision | Date | Source |
|---|---|---|---|
| ADR-0001 | avet doesn't search its tools' output to decide whether a failure is worth a retry. A source it can't read writes `.failed` like any other failure. | 2026-11-30 | |
| ADR-0002 | A finished chunk that scores under `jod` gets a warning and isn't encoded again. | 2026-11-30 | |
| ADR-0003 | avet writes FFVship's display model itself and takes SDR or HDR from the colors FFVship reads. `--resizeToDisplay` stays unused. | 2026-11-30 | |
| ADR-0004 | Target quality needs a hardware GPU and has no CPU fallback. `AVET_SOFTWARE_GPU` is only for the test suites. | 2026-11-30 | |
| ADR-0005 | avet writes HDR10+ and Dolby Vision metadata into the AV1 stream itself, not with encoder flags or ffmpeg's `dovi_rpu` bitstream filter. | 2026-11-30 | |
| ADR-0006 | A language code is checked for its form, not against a list of languages. | 2026-11-30 | |
| ADR-0007 | Target quality measures CVVDP as its floor and CAMBI against banding. VMAF scores and `luminance-qp-bias` aren't used. | 2026-11-30 | |
| ADR-0008 | avet doesn't tune the encoder, its threads or the number of parallel chunks, even where a measurement shows a gain. Encoder settings beyond each encoder's own defaults are up to the user, in `[encoder_params]`. A default that an encoder picks only from a source it reads itself, such as `luminance-qp-bias = 0` for HDR in SVT-AV1-Essential, avet passes on. | 2026-12-06 | |
| ADR-0009 | avet waits until a new file keeps its size and modification time for 6 s, checked every 3 s. `AVET_STABLE_INTERVAL_MS` shortens the interval only for the test suites. | 2026-12-08 | |
