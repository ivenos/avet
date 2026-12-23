# Own source reader based on FFMS2

## Context and Problem Statement

avet indexes the source once, then seeks to the first frame of each chunk. [FFMS2](https://github.com/FFMS/ffms2) seeks to wrong frames in some sources, needs patches to hand out the film grain, Dolby Vision and HDR10+ metadata of a frame, and avet uses little of it. FFVship, which scores target quality, has FFMS2 built in and reads the source through avet's index. How should avet read the source?

## Considered Options

- FFMS2
- BestSource
- Own code on FFmpeg's libraries, based on the video part of FFMS2

## Decision Outcome

Chosen option: "Own code on FFmpeg's libraries, based on the video part of FFMS2", because it returns the right frame after every seek and still writes FFMS2's index format, so FFVship can read most sources without a lossless copy. The code is in `src/ffms2/`.

[BestSource](https://github.com/vapoursynth/bestsource) also reads a video frame by frame, but it indexes a 7.3 GB 4K HEVC file in 315 s with 800 MB of memory, where FFMS2 takes 4 s and 17 MB. Reading frames is about as fast with both.

Every packet goes into the decoder with its place in the file, and the frame that comes out carries it. A seek that lands elsewhere or a frame the decoder leaves out doesn't shift the frames after it. A frame that is left out is replaced by the one before it.

The order of the frames comes from their timestamps. Where a file has decode times only, as in AVI, it comes from the picture types, or from the picture order count of H.264 and HEVC.

FFMS2 counts frames after a seek instead and gets some of these sources wrong. avet notes in the index which ones, and FFVship then compares against a lossless copy of each chunk instead of the source.

### Consequences

- Good, because no source has to be decoded from the start to get the right frames.
- Good, because avet gets the metadata of each frame without patches to a C++ library, and converts every frame whose size or format changes within the file.
- Bad, because a new FFMS2 version in FFVship can change the index format, which avet then has to follow.
- Bad, because FFVship reads other frames than avet from a chunk of a damaged source in which the decoder leaves out frames.
