Chat answers no longer repeat the earlier answers of the conversation.

The chat route stored each answer in the session from inside the streamed reply, after the session layer had already written the session when the response began, so the answer was never stored. The history held only the visitor's questions, every later request sent the model all of them unanswered, and each reply answered them all again, on both provider protocols. The route now reloads the session when the reply ends, appends the answer and saves it, keeping whatever another request wrote meanwhile.

The chat tile now sends one question at a time, its input and Send button waiting until the answer has finished streaming: a question sent before then was answered without the earlier answer and overwrote it in the session.
