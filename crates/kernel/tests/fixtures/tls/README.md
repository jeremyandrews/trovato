# Test certificates (BG16, `tls_connections_test.rs`)

A throwaway certificate authority (`ca.pem`), a server certificate for
`localhost` and `127.0.0.1` it signed (`server.pem`, key `server.key`), and
an unrelated authority (`other-ca.pem`), all valid for 100 years. They exist
only so the test can complete real TLS handshakes against local stand-ins;
nothing trusts them. The authorities' keys were discarded.
