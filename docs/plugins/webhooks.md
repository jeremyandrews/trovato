# Webhooks

The `trovato_webhooks` plugin tells another system when something happens on
your site. Each time an item, a comment or a user is created, changed or
deleted, every active endpoint that listens for that event is sent one signed
message. The other system can then fetch what changed, through the API, with
its own credentials.

## Adding an endpoint

You need the `administer webhooks` permission. Open **Configuration, Webhooks**
(`/admin/config/webhooks`) and choose **Add endpoint**.

- **Name**: what you call it.
- **URL**: where the message is sent. It must start with `https://`. A
  destination on a private network, or on the machine the site runs on, may
  start with `http://`, but only after the site's operator has allowed it for
  this plugin (see [An endpoint on a private network](#an-endpoint-on-a-private-network)).
- **Events**: the events this endpoint is sent. Choose at least one.
- **Active**: an endpoint that is not active is sent nothing.

After you save, the page shows the endpoint's **secret** once. Copy it into the
receiver now. The site keeps it, but never shows it again. If you lose it,
choose **Rotate secret** beside the endpoint: that makes a new secret, shows it
once, and the old one stops working at once.

Beside each endpoint you can also edit it, read its deliveries, send a test
event and delete it. Deleting an endpoint deletes its delivery log.

## Events

| Event | Sent when |
|---|---|
| `item.insert`, `item.update`, `item.delete` | a content item is created, saved or deleted; an upload to the media library is not one |
| `comment.insert`, `comment.update`, `comment.delete` | a comment is created, saved or deleted |
| `user.insert`, `user.update`, `user.delete` | an account is created, saved or deleted |
| `webhook.ping` | you choose **Send test event**; it is sent whatever events the endpoint lists |

## The message

Each delivery is a `POST` with a small JSON body. It carries no field values and
no account detail:

```json
{"event": "item.insert", "delivery": "0b1f6c1e-6a39-4a5f-8f0e-2d3c6f1d9a77",
 "timestamp": 1760000000,
 "entity": {"type": "item", "id": "2f0c9a52-0e0e-4a45-8a21-3a1f7d0b5c11", "content_type": "page"}}
```

`entity.content_type` is there for items only. For `webhook.ping`, `entity` is
`null`.

| Header | Holds |
|---|---|
| `Content-Type` | `application/json` |
| `User-Agent` | `Trovato-Webhooks` |
| `X-Trovato-Event` | the event name |
| `X-Trovato-Delivery` | the delivery id, the same as `delivery` in the body |
| `X-Trovato-Timestamp` | when this attempt was sent, in unix seconds |
| `X-Trovato-Signature` | `sha256=` and the hex signature |

## Checking the signature

The signature is the HMAC-SHA256, in hex, of the timestamp, a dot and the raw
body, keyed with the endpoint's secret. Check it over the exact bytes you
received, before you parse the JSON. Compare in constant time, and refuse a
timestamp more than a few minutes (five is usual) from your own clock, so a
captured message cannot be replayed later.

In a shell, with the exact body saved unchanged in `body.json`, the timestamp
in `$TS`, the secret in `$SECRET` and the `X-Trovato-Signature` value in
`$SIG`:

```sh
expected=$({ printf '%s.' "$TS"; cat body.json; } \
  | openssl dgst -sha256 -hmac "$SECRET" -hex | sed 's/^.* /sha256=/')
fresh=$(( $(date +%s) - TS ))
h() { printf '%s' "$1" | openssl dgst -sha256 -hmac blind -hex; }
if [ "${fresh#-}" -le 300 ] && [ "$(h "$SIG")" = "$(h "$expected")" ]; then
  echo valid
else
  echo invalid
fi
```

The body is read from the file, so a trailing newline in it is kept. A shell
has no constant time comparison, so the script compares keyed hashes of the two
values, which gives the attacker nothing to time.

In Python:

```python
import hmac, hashlib, time

def verify(secret: str, timestamp: str, body: bytes, header: str) -> bool:
    if abs(time.time() - int(timestamp)) > 300:
        return False
    signed = timestamp.encode() + b"." + body
    expected = "sha256=" + hmac.new(secret.encode(), signed, hashlib.sha256).hexdigest()
    return hmac.compare_digest(expected, header)
```

Answer with any `2xx` status as soon as you have the message, and do the work
afterwards.

## Retries, and what stops

Nothing is sent while the page that caused the event is being served: the
message is queued and sent a moment later.

- A `2xx` answer: delivered.
- `408`, `429`, any `5xx`, a timeout (10 seconds) or a network error: tried
  again, later each time, up to the queue's attempt limit. Every attempt carries
  the same delivery id.
- Any other status, an address the site refuses to reach, or an endpoint with no
  secret: not tried again.

An endpoint that was deleted or made inactive since the message was queued is
sent nothing.

## The delivery log

Choose **Deliveries** beside an endpoint (`/admin/config/webhooks/<id>/deliveries`).
It lists the newest first: the event, the status (`sent`, `retrying` or
`failed`), the status code, the attempts, how long the last attempt took, when,
and the first part of the response, or the reason when there was none. **Redeliver**
queues that delivery's message again, with a new delivery id and a new
timestamp. Entries older than 30 days are removed.

## An endpoint on a private network

The site refuses to send to a private or loopback address. To allow one
destination for this plugin, the operator sets `PLUGIN_HTTP_PRIVATE_ALLOW` and
restarts the site:

```sh
PLUGIN_HTTP_PRIVATE_ALLOW=trovato_webhooks@10.0.0.5:8080
```

Then an `http://10.0.0.5:8080/...` address is accepted in the form. See
[plugin development](../plugin-development.md#reaching-private-addresses-from-plugins)
for the entry formats.
