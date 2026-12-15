# Spotify video

Supply one or more local JPG, PNG or WebP images through v1 image cues or v2 scenes. Images stay on screen until the next scene. The cover fills the opening when the first scene starts later. Without a cover, the first scene image fills that interval. Image anchors use the same timeline as audio cues. Each scene image and cover must be at most 8192 pixels on either side, 16,777,216 pixels in total and 128 MiB on disk. Standard 4K images fit these limits. SceneChime checks the dimensions before rendering and limits the FFmpeg decoder's pixel count.

Install FFmpeg with libx264 and libass, plus ffprobe. The default mix is the with-music MP3 produced by scenechime mix beside the project file. Pass --audio to use a different local mix.

    scenechime render-video episode.yaml --profile spotify --dry-run
    scenechime render-video episode.yaml --profile spotify
    scenechime verify-video first-night-spotify.mp4 --profile spotify --audio first-night-mit-musik.mp3

The output defaults to <episode_id>-spotify.mp4. Use --output to set a local MP4 path. The rendered video uses a gentle zoom and a 600 ms transition between pictures. Imported legacy scenes use their anchor as the transition midpoint, rounded to the nearest video frame. If adjacent scenes are too close for a 600 ms transition, it is shortened symmetrically, or becomes a cut when there is no room. Other scenes begin their transition at their anchor. The report records both the anchor and the transition start and length in frames. The Spotify profile uses 1920 × 1080 at 30 fps, two-pass H.264 High with a 4.5 Mbit/s target and a keyframe each second, plus AAC-LC. The video may differ from the mix by one frame, and the AAC track may differ by up to 10 ms. The verifier also checks black frames, resolution, codecs, frame rate, bitrates and file size.

Subtitle cues supply the text and time for burned captions. The title card from episode metadata appears in the lower third on a translucent dark background above the regular captions. The export writes SRT and ASS sidecars and a JSON report. Provide timed subtitle cues for song lyrics. This command uses their timeline anchors and timing.

Mix and video rendering share an exclusive render lock. FFmpeg renders one segment at a time with a limited number of threads. The command verifies the staged MP4 before replacing the output. It backs up existing outputs when their contents change. Pass --keep-seg to keep the temporary render files for inspection.
