Lapsed group invitations are now deleted by the scheduled cron run.

The cron run calls `GroupService::sweep_invitations` as the task
`expire_group_invitations`: batches of 500 until one comes back short or the
task's time allowance passes, so a backlog clears over a few ticks. Each
deleted invitation's `expire` event runs in the scope of its group's own site.
An invitation names an existing account and stores no address; its notification
mail is an ordinary outbox message and ages out under the mail windows. Nothing else
needs removing. A partial index keeps the selection off the whole table.
