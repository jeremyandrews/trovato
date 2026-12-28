# Votes

Users cast one vote per kind per target. A target is an item or a comment. A
kind says what a vote is: stars, up or down, or one reaction from a set. The
kernel keeps the totals exact in the same transaction that changes a vote, and
shows them to the REST API, to a tap and to any gather.

Widgets, a rating field type and search boosts are not part of this page; they
come in a later part.

## Kinds

A kind is a configuration entity, `vote_kind.<name>`, imported and exported like
any other (`trovato config import`). It has no admin screen yet.

```yaml
name: rating
label: Rating
type: stars          # stars, updown or reaction
item_types: [article]      # items of these types accept the kind
comment_types: []          # comments on items of these types accept the kind
list_visibility: self      # self (default) or public
block_author: true         # the author cannot vote on their own target (default)
max: 5                     # stars only, default 5
half_stars: false          # stars only
prior_weight: 5            # stars only: C, in votes (default 5)
prior_mean: 3              # stars only: m (default the scale midpoint)
```

Comments have no type of their own, so `comment_types` names the item types
whose comments accept votes.

| Type | Value | Notes |
| --- | --- | --- |
| `stars` | 1 to `max`; half steps from 0.5 when `half_stars` | `max` is 2 to 10 |
| `updown` | -1 or +1 | |
| `reaction` | one key of an ordered set, stored as value 1 | default keys `like`, `love`, `laugh`, `wow`, `sad`, `angry` |

A reaction kind lists its set as `reactions: [{key: like, label: Like}, ...]`.
A change of a kind's prior moves every stored Bayesian average at once. A kind
that already has votes cannot change its type; delete it (which deletes its
votes) and make it again.

`list_visibility` decides who may see who voted. With `self` a user sees only
their own votes, through every path: REST, Gather, the data export. With
`public`, a gather may read every vote of the kind.

### Permissions

Each kind adds two permissions to the grid at `/admin/people/permissions`:

* `vote <kind>` casts and changes a vote.
* `view <kind> results` reads the aggregates and reaction counts over REST.

Retracting your own vote needs only that you may view the target. Anonymous
visitors never vote.

## The rules

A vote is refused unless all of these hold, checked in this order:

1. The kind exists and accepts the target's type (item type, or the item type a
   comment is on).
2. The user is signed in and holds `vote <kind>`.
3. The user is under the rate limit: 60 casts, changes and retracts a minute.
4. The target exists and the user may view it. A target the user may not view
   is answered as not found.
5. The user is not the author of the target, unless the kind sets
   `block_author: false`.
6. The value or reaction fits the kind.

## Aggregates and the formula

Three tables hold the data:

* `vote(id, kind, target_type, target_id, user_id, value, reaction, created,
  changed)`, unique on `(kind, target_type, target_id, user_id)`.
* `vote_aggregate(kind, target_type, target_id, count, sum, average,
  bayesian)`, primary key `(kind, target_type, target_id)`.
* `vote_reaction_count(kind, target_type, target_id, reaction, count)`, primary
  key on every column but `count`.

A cast, change or retract takes a lock on the one target, reads the user's
previous vote, writes the new one and applies the difference to the two
aggregate tables with upserts, all in one transaction. Fifty tasks voting on one
target leave the aggregates equal to a recount of `vote`. A target with no votes
has no aggregate row.

```
bayesian = (C * m + sum) / (C + count)
```

`C` is `prior_weight` (default 5 votes) and `m` is `prior_mean` (default the
midpoint of the scale, `(1 + max) / 2`, so 3 for five stars; with `half_stars` the scale starts at 0.5, so 2.75 for five stars). With no votes the
result is `m`; with many votes it approaches the plain average. For `updown` and
`reaction` kinds `C` is 0, so `bayesian` equals `average`.

A reaction kind has at most 24 reactions. A reaction that has votes cannot be
removed from the set; saving such a kind is refused. Saving a kind whose prior
is unchanged rewrites no aggregate.

When a target or a user is deleted, by any code path, a database trigger removes
the votes and recounts every target the user voted on. The cache tags of the
target (`item:<id>`, and for a comment the item it is on) are purged on every
change.

## REST

All three use `/api/v1/votes/{kind}/{target_type}/{target_id}`, where
`target_type` is `item` or `comment`. Errors are the usual JSON errors.

* `PUT` casts or changes the caller's vote. Body `{"value": 4}` for stars and
  up or down, `{"reaction": "love"}` for a reaction. Needs a CSRF token header
  and `vote <kind>`.
* `DELETE` retracts the caller's vote. Needs a CSRF token header.
  A `PUT` or `DELETE` answers with the caller's own vote, and with the
  aggregate and reaction counts only when the caller holds `view <kind> results`.
* `GET` answers `{kind, target_type, target_id, aggregate, reactions, mine}`:
  the aggregate (`count`, `sum`, `average`, `bayesian`, or `null`), the count of
  every reaction of the kind, and the caller's own vote. Needs
  `view <kind> results`. No other user's vote is ever in it.

Statuses: 400 for a bad value, 401 when not signed in, 403 for a missing
permission or the author rule, 404 for an unknown kind or a target the caller
may not view, 429 over the rate limit.

## From a plugin

A plugin that declares the `vote` host interface casts and retracts the acting
user's own vote, by the rules above. It is the way for a page of plain forms,
as the REST routes need a script for the token header.

```rust
use trovato_sdk::types::VoteRequest;

let answer = host::cast_vote(&VoteRequest::comment("helpful", &comment_id).value(1.0))?;
let answer = host::retract_vote(&VoteRequest::comment("helpful", &comment_id))?;
```

Both return what `PUT` and `DELETE` answer. A refusal is `-116` (no such kind or
target, or one the user may not view), `-117` (not allowed), `-118` (the ballot
or the target does not fit) or `-119` (rate limit). No call names another voter;
cron and queue workers act for no person and cannot vote, and neither can a
`tap_vote` handler. Totals and the user's own votes are read with the `query`
interface, as under Gather below.

## The tap

`tap_vote` is called after the transaction commits, on every cast, change and
retract, with this JSON (a notification; the answer is not read):

```json
{"event": "cast", "kind": "rating", "target_type": "item", "target_id": "...",
 "item_id": "...", "user_id": "...", "value": 4.0, "reaction": null,
 "previous_value": null, "previous_reaction": null,
 "aggregate": {"count": 1, "sum": 4.0, "average": 4.0, "bayesian": 3.17},
 "reactions": {}}
```

`event` is `cast`, `change` or `retract`. After the last retract `aggregate` is
`null`. Casting the vote a user already has changes nothing and sends nothing.
For a kind whose `list_visibility` is `self` the payload carries the event, the
target, the aggregate and the reaction counts but not `user_id`, `value`,
`reaction`, `previous_value` or `previous_reaction`: a subscriber learns the new
totals, never who voted what.

## Gather

The tables `vote_aggregate`, `vote_reaction_count` and `vote` are joinable, each
with its unique key, so a sort by `bayesian` or by one reaction's count joins one
row per target. A join must bind the key: the foreign field `target_id` plus
equality conditions on `kind` and `target_type` (and `reaction` for
`vote_reaction_count`).

`vote` is readable only for the viewer's own rows, and for every row of a kind
whose `list_visibility` is `public`. "Items I rated 5" is an `exists`
relationship on `vote` with conditions on `kind`, `user_id` and `value`; for
another viewer on a `self` kind it matches nothing.

A gather does not check `view <kind> results` on its own. Give the gather
`access.permission` the same permission, as the examples do.

### Example gathers

They live in `docs/examples/votes/`, with the two kinds they use. Nothing
installs them; import the files you want with `trovato config import`.

**Top rated** (`gather_query.top_rated.yml`): articles by Bayesian average of
the `rating` kind, with at least three votes.

```sql
SELECT "item".* FROM "item"
INNER JOIN "vote_aggregate" AS "r" ON "item"."id" = "r"."target_id"
  AND "r"."kind" = 'rating' AND "r"."target_type" = 'item'
WHERE "item"."status" = '1' AND "r"."count" >= 3
  AND "item"."stage_id" = '0193a5a0-0000-7000-8000-000000000001' AND "item"."type" = 'article'
ORDER BY "r"."bayesian" DESC, "item"."id" DESC LIMIT 11 OFFSET 0
```

The index `vote_aggregate (kind, target_type, bayesian DESC)` serves the sort.

**Most reacted** (`gather_query.most_reacted.yml`): articles by the total of
every reaction of the `reactions` kind. Each reaction vote counts one, so the
aggregate's `count` is the sum over the kind's reaction set.

```sql
SELECT "item".* FROM "item"
INNER JOIN "vote_aggregate" AS "r" ON "item"."id" = "r"."target_id"
  AND "r"."kind" = 'reactions' AND "r"."target_type" = 'item'
WHERE "item"."status" = '1'
  AND "item"."stage_id" = '0193a5a0-0000-7000-8000-000000000001' AND "item"."type" = 'article'
ORDER BY "r"."count" DESC, "item"."id" DESC LIMIT 11 OFFSET 0
```

To rank by one reaction instead, join `vote_reaction_count` with a condition on
`reaction` and sort by its `count`; the index
`vote_reaction_count (kind, target_type, reaction, count DESC)` serves it.

The same two gathers as JSON definitions (the YAML files hold them with their
labels and display):

```json
{"base_table": "item", "item_type": "article", "stage_aware": true,
 "access": {"permission": "view rating results"},
 "filters": [
   {"field": "status", "operator": "equals", "value": 1},
   {"field": "count", "table_alias": "r", "operator": "greater_or_equal", "value": 3}],
 "relationships": [{"name": "r", "target_table": "vote_aggregate",
   "local_field": "id", "foreign_field": "target_id",
   "conditions": [
     {"field": "kind", "operator": "equals", "value": "rating"},
     {"field": "target_type", "operator": "equals", "value": "item"}]}],
 "sorts": [{"field": "bayesian", "table_alias": "r", "direction": "desc"}]}
```

```json
{"base_table": "item", "item_type": "article", "stage_aware": true,
 "access": {"permission": "view reactions results"},
 "filters": [{"field": "status", "operator": "equals", "value": 1}],
 "relationships": [{"name": "r", "target_table": "vote_aggregate",
   "local_field": "id", "foreign_field": "target_id",
   "conditions": [
     {"field": "kind", "operator": "equals", "value": "reactions"},
     {"field": "target_type", "operator": "equals", "value": "item"}]}],
 "sorts": [{"field": "count", "table_alias": "r", "direction": "desc"}]}
```

## Your data

A user's data export includes a `votes` list of their own votes. Deleting an
account removes them, and every target they voted on is recounted.
