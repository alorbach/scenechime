# Role checks

`scenechime check roles project.yaml` reports possible role problems as JSON findings. It also reads explicit line-number hints in `metadata.image_brief_markdown` when a note says the lines are incorrectly or presumably assigned. Such a finding has code `role_note_in_brief` and carries its source and original note. Only matching speech line IDs are reported. The finding reflects the note and does not determine the correct voice. Check the recording and script before changing a role. An exception with `line_id` and `code: role_note_in_brief` suppresses a reviewed hint.
