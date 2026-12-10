The search AI endpoints (expand, summarize and followup) are now tested end to end against answers that start with a thinking block, hold several text blocks, or carry reasoning beside the text.
The OpenAI compatible parser read `message.content` only as a string, so an array of text parts gave an empty answer; it now joins the text parts in order and never reads `reasoning_content`.
