#!/bin/bash
# Produce the stage review transcript (B429, rerun for B441). Runs from the
# demo work dir, with DATABASE_URL set and `trovato serve` on port 34441.
set -u
T=${TROVATO:-/Users/jandrews/jesse-runs/runs/B441/target/debug/trovato}
URL=http://127.0.0.1:34441
PSQL=/opt/homebrew/opt/libpq/bin/psql
run() { echo "\$ trovato $*"; "$T" "$@" 2>/dev/null; echo "[exit $?]"; echo; }
note() { echo "# $*"; echo; }
note "Stage review transcript (B429, rerun for B441): a running kernel (trovato serve on 127.0.0.1:34441, pid $(cat serve.pid)) over a database seeded with stage 'spring' holding a new page with an alias and menu link, a pending revision of 'About us' (at /about-us on Live) that Anna edited on Live after spring did (live_modified), a pending revision of 'Pricing' that stage 'autumn' also has one of (cross_stage), an alias to a page only on 'autumn' (missing_target), and a deletion of 'Old offer', which has a Live alias and menu link. Spring's edits are revisions of the Live items, not copies."
echo "\$ curl -s -o /dev/null -w '%{http_code}' $URL/health/live"; curl -s -o /dev/null -w '%{http_code}' $URL/health/live; echo; echo
echo "\$ curl -s -w ' %{http_code}' $URL/api/v1/stages/spring/review   (no session: refused)"; curl -s -w ' %{http_code}' $URL/api/v1/stages/spring/review; echo; echo
run stage list
run stage review spring
echo "\$ trovato stage review spring --json"
"$T" stage review spring --json 2>/dev/null | tee review1.json; echo "[exit ${PIPESTATUS[0]}]"; echo
F1=$(python3 -c 'import json;print(json.load(open("review1.json"))["fingerprint"])')
note "An editor changes Live after that review: Ben saves a new revision of 'Pricing'."
SQL="INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created) VALUES ('00000000-0000-7000-9000-0000000c2002','00000000-0000-7000-8000-0000000c0002','00000000-0000-7000-8000-00000000a002','Pricing',1,'{}',extract(epoch from now())::bigint); UPDATE item SET current_revision_id='00000000-0000-7000-9000-0000000c2002', changed=extract(epoch from now())::bigint WHERE id='00000000-0000-7000-8000-0000000c0002';"
echo "\$ psql -c \"$SQL\""; $PSQL "$DATABASE_URL" -qc "$SQL"; echo
note "Publishing with the fingerprint of the review before that edit is refused as stale: nothing is written, the new review is printed, exit nonzero."
echo "\$ trovato stage publish spring --fingerprint $F1"
"$T" stage publish spring --fingerprint "$F1" 2>&1 | grep -v 'trovato::'; echo "[exit ${PIPESTATUS[0]}]"; echo
Q="SELECT s.machine_name AS stage, i.title, 'pending revision' AS what FROM stage_item_revision p JOIN stage_config s ON s.tag_id = p.stage_id JOIN item i ON i.id = p.item_id UNION ALL SELECT s.machine_name, i.title, 'item on the stage' FROM item i JOIN stage_config s ON s.tag_id = i.stage_id WHERE s.machine_name <> 'live' ORDER BY 1, 2"
echo "\$ psql -c \"$Q\"   (spring still holds its new page and its two pending revisions)"
$PSQL "$DATABASE_URL" -c "$Q"; echo
note "Review again choosing Overwrite for 'About us'; every other conflict is skipped."
echo "\$ trovato stage review spring --overwrite item:00000000-0000-7000-8000-0000000c0001"
"$T" stage review spring --overwrite item:00000000-0000-7000-8000-0000000c0001 2>/dev/null; echo "[exit $?]"; echo
F2=$("$T" stage review spring --json --overwrite item:00000000-0000-7000-8000-0000000c0001 2>/dev/null | python3 -c 'import json,sys;print(json.load(sys.stdin)["fingerprint"])')
run stage publish spring --fingerprint "$F2" --overwrite item:00000000-0000-7000-8000-0000000c0001
Q="SELECT s.machine_name AS stage, i.id, i.title, i.fields->'body'->>'value' AS body FROM item i JOIN stage_config s ON s.tag_id = i.stage_id ORDER BY 1, 3"
echo "\$ psql -c \"$Q\"   (one About us, on Live, same id, spring's text)"
$PSQL "$DATABASE_URL" -c "$Q"; echo
Q="SELECT s.machine_name AS stage, i.title, p.revision_id AS pending_revision FROM stage_item_revision p JOIN stage_config s ON s.tag_id = p.stage_id JOIN item i ON i.id = p.item_id ORDER BY 1, 2"
echo "\$ psql -c \"$Q\"   (spring's About us revision is current now; both Pricing revisions are still pending)"
$PSQL "$DATABASE_URL" -c "$Q"; echo
echo "\$ curl -s $URL/about-us | grep -o 'About us: [^<\"]*' | sort -u   (the original address shows spring's text)"
curl -s "$URL/about-us" | grep -o 'About us: [^<"]*' | sort -u; echo
echo "\$ psql -c \"SELECT alias, stage_id FROM url_alias ORDER BY alias\"   (/old-offer went with its item; /lookbook held on spring)"
$PSQL "$DATABASE_URL" -c "SELECT alias, stage_id FROM url_alias ORDER BY alias"; echo
note "The publish record, read back."
run stage publishes spring
ID=$($PSQL "$DATABASE_URL" -Atc "SELECT id FROM stage_publish ORDER BY started DESC LIMIT 1")
run stage publishes spring --id "$ID"
note "What is left on spring can be discarded without touching Live: the held alias."
run stage discard spring url_alias:00000000-0000-7000-8000-0000000f0002
run stage review spring
