# Scolta bundle contract fixtures

Requests and responses the canonical Scolta bundle (scolta-php `v1.4.0`,
`assets/js/scolta.js`) sends and reads, one pair per endpoint, and the
`degraded` answer for each. `docs/design/scolta-in-core.md`, "Scolta bundle
contract", says where each field comes from. `{{ITEM_URL}}` in a request is
replaced by the test with the URL of an item it created. Response files give
the shape: each field must be present with the same JSON type.
