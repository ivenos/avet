# Film grain

With `film_grain = true`, avet measures the grain each chunk lost in the encode and writes it into the finished chunk as AV1 film grain synthesis. The encoded picture itself doesn't change: the player generates the grain and adds it while playing.

- There's nothing to set. Strength, grain size and color grain come from comparing the chunk with its source.
- Every frame has its own strength, pattern and seed. A frame the source shows again keeps its grain.
- Only grain comes back. Detail the encode lost isn't replaced with grain, and black bars stay clean.
- A chunk that can't be measured gets no grain, and the log says so.

## How it works

1. **Measure** (`measure.rs`, `picture.rs`, `spectrum.rs`): avet decodes source and encode side by side and compares their fine texture in blocks of 32x32 pixels: how strong it is, and how it spreads over grain sizes and directions. Frames are measured in bands of 128 rows. Above about one megapixel, each frame covers only some of the bands and the next one continues with others.
2. **Tell grain from detail** (`fit.rs`, `shift.rs`): the calmest blocks at each brightness show how much grain the source has. For some frames of the chunk, avet also compares blocks spread over the picture with the same place in the frame before, because detail stays and grain changes. In color, the blocks that aren't calm count too, unless much of their texture changes because motion couldn't be followed. It follows motion to fractions of a pixel, also in zooms and turns, or the detail in a slow pan would count as grain. Where motion is too fast to follow, much of the detail is left over, in the source as well as in the encode. avet leaves such frames out, or limits the grain at that brightness to what similar brightness shows. Blocks with much more texture than the grain hardly count. Where a brightness has no calm blocks, only the change between frames decides. Clean areas at similar brightness limit that, or the moving lines of a cartoon would count as grain.
3. **Find the strength** (`fit.rs`): for every frame and brightness, avet picks the strength that brings the texture of the encode plus grain closest to the source. Neighboring frames count too, so the grain doesn't flicker. Where that grain would change more from frame to frame than in the source, avet weakens it by part of the difference. The grain can't exceed twice the variance of the source's grain.
4. **Find the pattern** (`fit.rs`, `outlook.rs`, `synth.rs`): avet computes the filter that gives the noise the source's grain size and direction. It works out what the grain of this filter looks like and corrects the filter until the result fits. Very coarse grain is generated the way a decoder does it instead, because there the calculation is off. The filter of coarse grain, mostly in color, can need larger values than AV1 allows. avet then smooths the whole filter until it fits, because cutting off single values would change the pattern. Decoders cut off grain values above a limit, which spoils coarse grain, so avet lowers the noise with `grain_scale_shift` until hardly any value reaches that limit.
5. **Adjust each frame** (`fit.rs`): every frame has its own seed, which decides the random pattern a decoder draws, and each pattern is a bit off from what the filter gives on average. avet generates the pattern of the frame exactly as a decoder does and corrects filter and strength for it. Most of the grain below one brightness step is lost when a decoder rounds it, so there avet picks the strength by what is left after rounding. Apart from repeated frames, no seed comes back within 65,535 frames.
6. **Write** (`stream.rs`): avet adds the values to the frame headers of the chunk and copies everything else unchanged.

## Comparison

| | Version | Settings |
| --- | --- | --- |
| avet | development version of December 30, 2026 | `film_grain = true` |
| [regrain](https://github.com/Rabbit-Company/regrain) | 0.6.0 | `--full-strength --merge 0` |
| [SVT-AV1-Essential](https://github.com/nekotrix/SVT-AV1-Essential) | 4.3.1 | `--film-grain -1`, which picks the strength itself |
| Encode | SVT-AV1-Essential 4.3.1 | `--preset 4 --crf 26 --keyint 120` |
| Decoder | ffmpeg 9.1 with dav1d | |

All three get the same source and the same encode settings. The clips come from the scenes in [Reference footage](../reference-footage.md): eight to eleven pieces of 48 frames per film. SDR and HDR versions count as separate clips. avet was tuned on other films, except for Nocturne and Sol Levante. Sita Sings the Blues revealed a bug that is fixed in the version measured here.

### Single frames

How far the strength of the grain is from the source, in spots where the source shows grain.

<p>
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../.github/assets/film-grain-frames-on-dark.svg">
  <img alt="How far the grain strength is from the source for 13 clips. On average 10% with avet, 18% with regrain and 24% with SVT-AV1-Essential." src="../../.github/assets/film-grain-frames-on-light.svg">
</picture>
</p>

avet optimizes for almost exactly this, so it's expected to win here. The next chart is the more independent check.

### From one frame to the next

How much a pixel changes between two frames in spots without motion, compared with the source. That is the movement of the grain during playback. Nocturne in HDR has almost no such spots, so it can't be measured this way. The chart doesn't show whether the grain is too fine or too coarse.

<p>
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../.github/assets/film-grain-motion-on-dark.svg">
  <img alt="How much more or less the grain moves than in the source for 12 clips. The average deviation is 11% with avet, 17% with regrain and 18% with SVT-AV1-Essential." src="../../.github/assets/film-grain-motion-on-light.svg">
</picture>
</p>

### Speed

<p>
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../.github/assets/film-grain-speed-on-dark.svg">
  <img alt="CPU minutes per minute of video. In 1080p and 2K, the encode takes 6.2 minutes without film grain, 7.8 with avet, 6.9 with regrain and 6.5 with SVT-AV1-Essential. In 4K, it takes 17.6, 20.4, 19.7 and 18.3 minutes." src="../../.github/assets/film-grain-speed-on-light.svg">
</picture>
</p>

avet takes the most time of the three. With these encoder settings, it adds 27 % to the encode in 1080p and 2K and 16 % in 4K. The slower the encode, the smaller that share gets.

Measured on 8 threads, on 144 frames each of Sita Sings the Blues and Cosmos Laundromat, and on 96 frames each of Ghostbusters, The Matrix and Skyfall in 4K. The time to decode the source isn't included.

### Where avet does well and where not

- In a single frame, avet is the closest in all 13 clips. Its strength is off by 9.8 % on average, close to the 9.0 % that AV1 allows at best. The grain size is off by 12.4 %, against 23.2 % with regrain and 30.0 % with Essential.
- Nocturne also exists without grain, so the HDR version can be checked against the grain that was really added. There, avet's strength is off by 3.2 %, regrain's by 8.6 % and Essential's by 10.4 %.
- In slow pans, detail easily gets mistaken for grain. In a test with stills that were moved by half a pixel per frame and got known grain, avet adds the same amount as without motion. regrain adds a third more, and Essential almost four times as much.
- During playback, avet is the closest in 4 of 12 clips and on average. regrain wins in four, Essential in three, and The Matrix is a tie between avet and Essential.
- In the dark parts of American Maker, avet's grain moves 31 % too little. The source has patches there that are more than 8 pixels wide, too coarse for AV1's grain filter. regrain and Essential come close to the right amount, but with much finer grain than the source has.
- In Sita Sings the Blues, avet's and Essential's grain moves 33 and 37 % too little, while regrain is almost exact.
- The strong grain of Nocturne moves 12 % too little in SDR, and in Sol Levante the grain moves 16 % too much in HDR.
- Color grain is off by 14 % on average, against 19 % with regrain and 23 % with Essential. AV1 would allow 12 %. The Matrix and Skyfall are the furthest off. In one Skyfall scene, most of the color texture stands still in the source, and AV1 grain always moves. avet leaves the still part out, so a single frame has too little of it, but the movement matches the source.
- Sita Sings the Blues and Cosmos Laundromat have hardly any grain, so their large percentages come from few spots and small differences.
- Nobody has compared the results in a blind test yet, and the numbers don't say how visible a difference is.

## Changing it

- Compare the result with the source on the [reference footage](../reference-footage.md), both in single frames and from one frame to the next. Grain that stands still looks right in every single frame.
- Check a change on films outside the reference footage too, or avet ends up tuned to these scenes.
- Encode the scenes with preset 4 to 6. Faster presets keep a different amount of grain.
- The unit tests in `src/grain.rs` check the generated grain against the AV1 specification. Any difference there means that players show other grain than avet computed.

## Rationale and alternatives

- regrain does the same job as a separate program. Its grain is further from the source, it also adds grain where the encode only lost detail, and in some scenes its pattern shows as a grid or stripes.
- The encoder's own `film-grain` measures the grain by denoising the source before the encode. avet measures after the encode, so it knows what is really missing. In single frames that is much closer to the source.
- Denoising the source first makes the file smaller, but it cost fine detail, and the grain matched the source less well.
- One set of values per scene would take less space, but strength and pattern change within a scene.
- Measuring only 0.7 megapixels per frame instead of 1.1 would save time, but the grain gets less accurate.
- Generating six random patterns per frame and keeping the best one took longer and was no closer to the source than one pattern with a filter corrected for it.

## Drawbacks

- AV1 allows one strength for each brightness. Where a clean area and a grainy one are equally bright, like the sky and the noisy meadow in Cosmos Laundromat, avet can't match both and rather leaves grain out.
- Where the whole picture changes in every frame of a scene and nothing can be followed, avet takes some of the detail for grain.
- AV1 can only vary the strength by brightness. Where two areas of the same brightness have different grain, both get the same.
- AV1 can only repeat the grain of a whole frame. Compressed sources repeat it in parts of the picture, so grain that matches their single frames moves too much during playback.
- The values take about 13 MB per hour of video.
- Measuring takes about 0.07 s of CPU time per frame in 1080p and 0.12 s in 4K. Part of that is the search for motion between pixels. Without it, slow pans get several times too much grain. A 4K chunk of two seconds needs about 0.6 GB of memory, longer ones more: in 1080p, about 0.4 MB for each further frame.
