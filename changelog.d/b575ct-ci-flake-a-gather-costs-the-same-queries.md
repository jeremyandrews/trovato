The test that a gather costs the same queries for one author as for twenty no
longer fails because of its neighbours. It counted on the app its file shares,
where a test that borrows any account as its author could pick this one's and
leave it in the user cache, so the first gather needed no author lookup: 5
queries against 6. It now counts on an app of its own, each time from empty
caches, and a failure prints both gathers' statements.
