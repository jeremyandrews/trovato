Chat answers no longer repeat the earlier answers of the conversation.

The chat route stored each answer in the session from inside the streamed reply, after the session layer had already written the session when the response began, so the answer was never stored. The history held only the visitor's questions, every later request sent the model all of them unanswered, and each reply answered them all again, on both provider protocols. The route now stores the question and its answer together when the reply completes, saving the session itself after reloading it so that a CSRF token or language written by another request since the reply began is not replaced by the older copy. A history is read as its whole exchanges only, so a question whose answer never arrived (a failed or interrupted stream, or a session stored before this release) is not sent to the model again.

The chat tile sends one question at a time, its input and Send button waiting until the answer has finished streaming.
