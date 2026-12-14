# Image brief and contact sheet

`scenechime brief <project>` previews a Markdown image brief, a structured scene list and a redo list. The brief includes the cast's appearance, size, reference image and rules together with each scene's resolved time, anchor, characters and prompt. Image cues and scene entries are included. Scene timestamps come from the resolved timeline.

The command warns when a non-title, non-song image lasts less than 15 seconds or more than 20 seconds, with a separate code above 30 seconds. It checks assigned characters against the cast and the relevant speech section. Image files are checked with ffprobe for presence, readability, 16:9 dimensions, a 1280×720 minimum and duplicate assignment. These checks do not determine the visual quality or whether an image actually contains the right characters.

`scenechime contact-sheet <project>` previews a labeled JPEG contact sheet. Each scene must have a readable image. Rendering requires ffmpeg with the drawtext filter and an available font. Labels include scene ID, resolved time and anchor.

Both commands preview by default. `--apply` writes to `scenechime-brief` beside the project, leaving legacy image briefs and scene lists untouched. Use `--output-dir <directory>` to select another destination. Existing generated outputs are backed up before changes, and unchanged outputs are reused. The brief writes `bildauftrag.md`, `scenes.json` and `redo.json`. The contact sheet is `contact-sheet.jpg`.

The JSON response limits warnings to five by default. Pass `--details` for every warning. The generated `redo.json` always contains the complete list.

When present, the project’s `metadata.image_brief_markdown` is preserved in an imported source appendix. The generator refuses output paths that collide with the project or referenced inputs. It also refuses to replace an existing `scenes.json` that it did not generate.
