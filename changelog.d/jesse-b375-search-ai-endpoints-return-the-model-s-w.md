The search AI endpoints (expand, summarize and followup) are now tested end to end against answers that start with a thinking or redacted thinking block, hold several text blocks, or carry reasoning beside the text, for both provider protocols.

The OpenAI compatible parser read `message.content` only when it was a string, so a server that returns an array of text parts gave an empty answer. It now joins the text parts in order, ignores other part types, and never reads `reasoning_content`.
