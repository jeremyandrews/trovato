`comment_thread_settings_test::a_deep_reply_names_its_parent_without_another_user_read`
no longer fails now and then in full runs with "the deep reply's page reads no
user the first page does not" (4 against 3). It had failed in CI Test and
Coverage shards and in local full runs since it was added, and always passed
alone.

The cause was in the test, not in the comment thread. It clears the user cache
and counts the user reads of two pages of one item, and that item was written
by the anonymous account, like every item the other tests of the binary
render. Every test of the binary shares one server state and so one user
cache, and another test's item page could load the anonymous account into it between the clear and the measured page:
that page read its author for free and the other did not. The pages read the
same users; one of them had a read done for it.

The measured item is now written by an account the test creates, whom no other
test reads, so a neighbour cannot warm or share that page's author, and no user
is read from the cache twice in one page, so a cache clear arriving partway
through cannot add a read either. A new test,
`a_neighbours_user_lookup_leaves_the_count_alone`, loads the anonymous account
into the cache between the clear and each page and requires the same count; it
failed, 3 against 4, while the item was the anonymous account's. The assertion
of the original test is unchanged.
