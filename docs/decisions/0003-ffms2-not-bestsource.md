---
date: 2026-12-09
---

# FFMS2, not BestSource

## Context and Problem Statement

avet reads the source with [FFMS2](https://github.com/FFMS/ffms2): it indexes the file once, then seeks to the first frame of each chunk. FFVship, which scores target quality, opens the source with FFMS2 too and reads it through avet's index. [BestSource](https://github.com/vapoursynth/bestsource) also reads a video frame by frame and reads some sources correctly that FFMS2 gets wrong. Should avet read the source with BestSource?

## Considered Options

- FFMS2
- BestSource

## Decision Outcome

Chosen option: "FFMS2", because FFVship reads the source with FFMS2 and avet's index, so avet and FFVship see the same frames. FFMS2 also indexes a 7.3 GB 4K HEVC file in 4 s with 17 MB of memory, where BestSource takes 315 s and 800 MB. Reading frames is about as fast with both.

This holds while FFVship reads the source itself.

### Consequences

- Good, because indexing a film takes seconds and almost no memory.
- Good, because avet bundles one library to read the source, which FFVship needs anyway.
- Bad, because FFMS2 seeks to wrong frames in some sources that BestSource reads correctly. avet decodes MPEG-4 Part 2 with B-frames and MPEG-TS with repeated timestamps from the start instead.
- Bad, because an MPEG-TS whose timestamps wrap within its first minute still decodes to wrong frames.
