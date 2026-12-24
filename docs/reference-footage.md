# Reference footage

A small selection of films and scenes for testing and comparing video tools. Together they cover the kinds of picture that are hard to get right. Results from different people can be compared, because everyone uses the same material.

The [free films](#free-films) can be downloaded by anyone. The [commercial films](#commercial-films) are well-known classics that many people already own.

The selection is made for films and series. Games, screen recordings, live sports and interlaced video are not covered.

## What they cover

| Picture | Why it's hard to get right | Films |
| --- | --- | --- |
| Film grain and noise | A fine random pattern that is different in every frame. It's easily smeared or lost. | American Maker, Nocturne, StEM2, Ghostbusters, The Matrix |
| Dark scenes | All the detail sits in a few shades close to black. | StEM2, American Maker, Ghostbusters, The Matrix, Skyfall |
| Skies, haze and glows | The brightness changes so slowly that every step can show up as a visible band. | StEM2, Sita Sings the Blues, Ghostbusters, Skyfall, The Lion King |
| Faces and normal conversation | People notice the smallest flaw in skin. Most of any film looks like this. | StEM2, American Maker, Ghostbusters, The Matrix, Skyfall |
| Fire, smoke, sparks, snow, rain and water | They have no fixed shape and look different in every frame. | StEM2, Sol Levante, Nocturne, American Maker, Ghostbusters, The Matrix, Skyfall, The Lion King |
| Fast motion | Little of the last frame can be reused. | StEM2, Nocturne, The Matrix, Skyfall, The Lion King |
| Fine patterns | Threads, fabric and rows of windows start to flicker or turn into false patterns. | American Maker, The Matrix, Skyfall |
| Cuts, fades and flashes | The picture changes completely, at once or little by little. A flash looks like a cut but isn't one. | StEM2, American Maker, Sol Levante, Sita Sings the Blues, Ghostbusters, The Matrix, Skyfall, The Lion King |
| Still camera | Little or nothing moves except the grain. Changes from one frame to the next are easy to see and to measure. | Nocturne, Ghostbusters, The Matrix, Skyfall, The Lion King |
| Dust and scratches | Old prints have them, and tools have to tell them apart from the picture. | American Maker |
| Black bars | They have to be cut off without losing a part of the picture, even when it's almost black too. | American Maker, Ghostbusters, The Matrix, Skyfall. The Lion King has none, so nothing may be cut off there |
| Drawn animation | Clean lines and flat areas make every flaw visible. | Sita Sings the Blues, Sol Levante, The Lion King |
| Computer animation | Fur, grass and strong colors are full of fine detail. | Cosmos Laundromat |
| Text and graphics | Thin, sharp edges get blurry or grow a halo. | StEM2, Sita Sings the Blues, Ghostbusters, The Matrix, Skyfall, The Lion King |
| HDR | Bright highlights and strong colors go beyond what SDR can show. | All except American Maker and Sita Sings the Blues |

## How they were chosen

- They look like what people watch. All of them are finished films with an edit and a final look, not camera tests.
- The quality is high. The free films are studio masters or a high-quality film scan, the commercial ones are on UHD Blu-ray.
- Each one adds something. Every film shows a kind of picture or a style that the others don't.

## How to use them

Use all films for every test. Only the length depends on the test:

- Picture quality: the listed scenes. Most of them are hard to get right, a few are normal conversations, because that's what most of a film looks like.
- Cuts, file size and speed: the whole films. They also contain the easy parts.

Some films come in more than one version. These are separate tests, not a choice:

- Test both SDR and HDR if your tool supports both. The only exception: without HDR support, use the SDR versions and leave out the films that are only listed in HDR.
- Nocturne without grain is not a test of its own. It's the original to compare the HDR version with grain against.
- Name the version when you share results. SDR and HDR results can't be compared with each other.

## Free films

The times are rounded to full seconds, so a scene can start or end with up to half a second of its neighbor.

### StEM2 (2022)

A short film the [American Society of Cinematographers](https://dpel.aswf.io/asc-stem2/) made for testing. It has more kinds of difficult scenes than any other film here, and the natural noise of a digital camera.

- 0:15-0:33: lamp in a dark, hazy cave
- 2:02-2:31: glowing displays in front of a dark face, with strong colors and thin lines
- 3:12-3:33: face in daylight, a cut to pure white, then a fade into sparks
- 3:46-4:05: flickering welding light, then a calm sky and a woman in a car
- 4:22-4:36: sparks close to the lens. Some fill half the picture for one frame, but there's no cut
- 5:01-5:20: run from a dark cave into bright light in a single shot, a cut from pure white, then dry grass
- 6:13-6:28: smoke and dust, with a cut at 6:22 that is hard to detect
- 7:06-7:28: car chase with fast motion and many cuts
- 9:12-9:26: car at night, with cuts from one dark shot to the next
- 10:24-10:45: quiet scene in a dim hospital room
- 13:03-13:23: title cards on pure black that fade in and out, without a cut

[stem2-cuts.txt](stem2-cuts.txt) lists all 194 hard cuts in the film, checked by eye. Each line is the number of the first frame after a cut, counted from 0. The SDR and HDR versions have the same cuts. Fades and flashes are not in the list. It shows what a viewer sees as a cut. An encoder can have good reasons to start a new scene somewhere else, so compare file size and quality there instead.

Download: [SDR, 69 GB](https://aswf-dpel-assets.s3.amazonaws.com/asc-stem2/ASC_StEM2_178_UHD_24_100nits_Rec709_Stereo_ProRes422HQ.mov) and [HDR, 60 GB](https://aswf-dpel-assets.s3.amazonaws.com/asc-stem2/ASC_StEM2_178_UHD_ST2084_1000nits_Rec2020_Stereo_DNxHR_HQX.mov), [ASWF Digital Assets License 1.1](https://dpel.aswf.io/asc-stem2/)

### American Maker (1960)

A film about American factories and craftspeople, made for Chevrolet. The [Prelinger Archives](https://archive.org/details/200723_American_Maker) scanned a 35 mm print in 5K, so this is real film grain. The print also has some dust and scratches. The picture is 5120x2640 with black bars at the top and bottom, `crop=5120:2640:0:600` in ffmpeg removes them.

- 1:02-1:29: children on a beach in front of breaking waves
- 6:23-6:48: looms and fabric with very fine patterns
- 11:19-11:57: man talking in front of a plain wall, a single shot without a cut
- 14:32-14:44: lightning, a cut at 14:35 to a window with three flashes that aren't cuts, then an almost black room

Download: [SDR, 346 GB](https://archive.org/download/200723_American_Maker/200723_American_Maker_master.intros.mov), marked as public domain [in an earlier upload](https://archive.org/details/American1960)

### Nocturne (2018)

A ballet short by [Netflix](https://opencontent.netflix.com/) in 60 fps. This version has film grain that was added afterwards. It's stronger than in most films, so it shows the extreme case. The original without grain is available too. It matches the HDR version with grain frame by frame, so you can see exactly what a denoiser removes or how close synthetic grain comes.

- 1:48-1:52: still house wall with a window at dusk
- 7:54-7:59: dancers in dense falling snow

Download: [SDR, 95 GB](https://s3.amazonaws.com/download.opencontent.netflix.com/Nocturne/nocturne_filmgrain/nocturne_60fps_uhd_filmgrain_sdr.mov) and [HDR, 93 GB](https://s3.amazonaws.com/download.opencontent.netflix.com/Nocturne/nocturne_filmgrain/nocturne_60fps_uhd_filmgrain_hdr.mov), for comparison [HDR without grain, 82 GB](https://s3.amazonaws.com/download.opencontent.netflix.com/Nocturne/nocturne_60fps/imf/nocturne_60fps_s01e03_vdm_hdr_p3d65_pq_20180307_02_3840x2160_dovi_4000nit_imf_ml8_3200Mbps.mxf), [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)

### Sol Levante (2020)

An anime short by [Netflix](https://opencontent.netflix.com/) with detailed, painted pictures and a lot of light effects.

- 0:20-0:34: thin glowing lines over detailed backgrounds
- 1:31-1:45: volcano, flames fill the picture, with a bright flash at 1:36 that isn't a cut

Download: [SDR, 16 GB](https://s3.amazonaws.com/download.opencontent.netflix.com/SolLevante/sdr/SolLevante_SDR_UHD_24fps.mov) and [HDR, 37 GB](https://s3.amazonaws.com/download.opencontent.netflix.com/SolLevante/hdr10/SolLevante_HDR10_r2020_ST2084_UHD_24fps_1000nit.mov), [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)

### Sita Sings the Blues (2008)

A feature-length cartoon by [Nina Paley](https://www.sitasingstheblues.com/). Most of it has flat colors and sharp outlines, the opposite of Sol Levante. The file is lossless, in 1080p and 8 bit.

- 39:50-40:06: characters in flat colors in front of a garden
- 46:57-47:30: night sky with smooth color gradients, five short dissolves and a fast camera move at 47:06 that isn't a cut
- 1:18:50-1:19:10: small white text that scrolls over black, next to a still drawing

The file is stored as RGB, but most encoders need YUV. This converts it with the right colors:

```bash
ffmpeg -i scene.mov -vf "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709" -c:v ffv1 yuv.mkv
```

Download: [SDR, 210 GB](https://archive.org/download/Sita_Sings_the_Blues/SSTB_2009_02_1920x1080.mov), [CC0](https://archive.org/details/Sita_Sings_the_Blues) (some of the songs have [other licenses](https://www.sitasingstheblues.com/license.html))

### Cosmos Laundromat (2015)

A short film by the [Blender Foundation](https://studio.blender.org/projects/cosmos-laundromat/), made entirely on the computer. This master is in 2K.

- 1:05-1:39: sheep with thick wool in tall grass
- 8:40-9:15: four seconds of black, then a pink jungle in strong colors

Download: [HDR, 22 GB](https://s3.amazonaws.com/download.opencontent.netflix.com/TechblogAssets/CosmosLaundromat/Cosmos_Laundromat_Dolby_Vision_24p_2048x858_LtRt_IMF/Cosmos_Laundromat_Dolby_Vision_24p_2048x858.mxf), [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)

### Download a single scene

[ffmpeg](https://ffmpeg.org) can download one scene without loading the whole file. This saves the title cards from StEM2 in their original quality:

```bash
ffmpeg -ss 13:03 -i https://aswf-dpel-assets.s3.amazonaws.com/asc-stem2/ASC_StEM2_178_UHD_24_100nits_Rec709_Stereo_ProRes422HQ.mov -t 20 -c copy scene.mov
```

A scene from American Maker is large, about 2.3 GB for 10 seconds.

## Commercial films

All of them are on UHD Blu-ray in HDR. Name the edition when you share results, because the picture can differ and the times can be shifted. The times below are for the UHD Blu-ray with 23.976 fps, rounded like above. They fit if the video in your file has the running time given here. The sound can be longer, so a player may show up to half a minute more.

### Ghostbusters (1984)

An older film with a lot of grain. Unlike American Maker, it's in HDR and has many dark scenes. The effects shots have much less grain than the rest, so the grain changes from one shot to the next. Running time 1:45:08.

- 2:23-2:39: scream, then a bright red cartoon logo and the title over a moving picture
- 16:46-16:59: skyline under a blue sky, then a stone figure above a busy street. The camera stands still in the second shot
- 37:33-37:50: glowing beams in a dim ballroom, with several flashes that aren't cuts
- 39:27-39:48: reporter in the street, then newspapers that slide in over dark and bright pictures
- 42:59-43:13: two people talking in front of a fountain in daylight, a single shot
- 47:26-47:46: normal conversation in an office
- 1:04:24-1:04:45: two people in a car at night with passing headlights, then a dark morning sky
- 1:08:12-1:08:28: smoke that turns the whole picture white
- 1:09:03-1:09:20: skyline in haze, almost still at first, then bright pink lights that fly through the picture
- 1:38:01-1:38:30: dissolve from a dark to a bright scene at 1:38:06, then names that fade in and out over a hugging couple and a cheering crowd

### The Matrix (1999)

A film with the fine grain that many films of its time have, between the heavy grain of Ghostbusters and the clean picture of Skyfall. It's very dark overall and has a strong green tint, but also a scene in pure white. Running time 2:16:19.

- 1:02-1:29: thin green numbers on black, a flight through one of them, then a sudden bright light
- 19:42-19:56: normal conversation in front of a plain, evenly lit wall
- 22:51-23:08: heavy rain at night, wet car windows and very dark faces, with a light that flickers across two cuts at 23:06
- 39:26-39:53: white room, one of the brightest pictures in the film, a single shot
- 51:08-51:31: fight in warm light with fast motion and quick camera moves
- 57:18-57:34: busy square where the crowd freezes at 57:20. The camera stands still and only two men keep moving. Everywhere else, only the grain changes
- 1:13:42-1:13:58: normal conversation in a dim kitchen
- 1:38:55-1:39:05: long racks that rush past a white background, then stand still
- 1:45:29-1:45:48: almost black room, then flames, then a dark room again
- 1:48:14-1:48:28: gunfire that flickers over the whole picture, with flying glass and water
- 1:51:07-1:51:26: helicopter crashes into a glass skyscraper, its fine lines ripple, then an explosion

### Skyfall (2012)

A modern film with a very clean picture. It was shot digitally, so there's no film grain to hide a flaw in the dark scenes and the fog. Running time 2:23:10.

- 3:19-3:33: car chase through a crowded market in sunlight, with fast motion and many cuts
- 13:04-13:28: man sinking in dark water, a fade to black, then white names over murky blue-green water
- 38:48-39:06: normal conversation in a museum, with paintings in the background
- 41:35-41:58: city at night from the air, with thousands of small lights
- 49:19-49:42: two men fighting as black shapes in front of a bright blue screen, a single shot with gunfire at 49:24 and 49:26
- 51:36-51:52: dissolve from a lamp to a dark city at 51:39, then a room with warm lights
- 54:54-55:17: glowing lanterns on black water, in strong red and orange
- 1:10:39-1:11:09: large hall full of thin cables, seen from behind a seated man. The camera hardly moves and a second man walks up from far away, a single shot
- 1:53:58-1:54:04: house in fog under a plain gray sky. The camera stands still
- 1:59:00-1:59:20: gunfight in the dark with short flashes and many cuts
- 2:06:19-2:06:32: black figures in orange fog in front of a burning house, with an almost black shot at 2:06:27

### The Lion King (1994)

Classic hand-drawn animation with large flat areas and soft painted skies, in a very different style than Sol Levante. Many drawings stay on screen for two frames. In calm shots like the conversation at 12:15, nearly every second frame repeats the one before. Running time 1:28:24.

- 0:42-0:52: sun rising into a dark red sky that gets brighter all the time, a single shot
- 1:50-1:55: ants on a branch in front of a blurred background, then the focus moves to a herd of zebras
- 4:30-4:40: landscape, a hard cut to a red title on black, then a fade-out
- 7:28-7:46: rain with dissolves at 7:30, 7:35 and 7:45, and a dark tree with lightning flashes that aren't cuts
- 12:15-12:35: normal conversation, with flat colors and thin black outlines
- 16:41-17:01: song in very strong colors with quick cuts
- 25:12-25:33: small stars in a dark blue night sky, slowly zooming out
- 33:00-33:23: herd of hundreds of animals, with fast motion and many small details
- 35:52-36:05: dusty valley with almost no contrast. The camera stands still and a small lion walks in
- 1:06:53-1:07:19: lion made of soft, glowing clouds that change from blue to orange, with a cut to a sharply drawn lion at 1:07:07
- 1:19:34-1:20:02: fight in slow motion in front of a red sky full of sparks, then flames fill the picture
