# Source reader

avet indexes the source once, then seeks to the first frame of each chunk. The code for it is in `src/ffms2/`, uses FFmpeg's libraries and is based on the video part of [FFMS2](https://github.com/FFMS/ffms2). FFVship, which scores target quality, has FFMS2 built in and reads the source through avet's index.

Every packet goes into the decoder with its place in the file, and the frame that comes out carries it. avet compares it with the index, so a seek that lands elsewhere or a frame the decoder leaves out does not shift the frames after it. A frame that is left out is replaced by the one before it.

The order of the frames comes from the picture order count of H.264 and HEVC, from the picture types of MPEG-1, MPEG-2 and MPEG-4, and from the timestamps of other codecs. Where such a file has decode times only, as in AVI, it comes from the picture types too.

FFMS2 counts frames after a seek instead and gets some of these sources wrong. avet notes in the index which ones, and FFVship then compares against a lossless copy of each chunk instead of the source.

## Rationale and alternatives

avet needs little of what FFMS2 does: an index, exact seeking and the frames with their metadata. With code of its own, avet gets the film grain, Dolby Vision and HDR10+ metadata of each frame without patches to a C++ library, and converts every frame whose size or format changes within the file.

avet writes FFMS2's index format, so FFVship can read most sources without a lossless copy.

[BestSource](https://github.com/vapoursynth/bestsource) also reads a video frame by frame. It indexes a 7.3 GB 4K HEVC file in 315 s with 800 MB of memory, where FFMS2 takes 4 s and 17 MB. Reading frames is about as fast with both.

## Drawbacks

- A new FFMS2 version in FFVship can change the index format, which avet then has to follow.
- FFVship reads other frames than avet from a chunk of a damaged source in which the decoder leaves out frames.
