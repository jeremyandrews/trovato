A kernel with no `RUST_LOG` no longer logs every request at DEBUG: the default filter is `info,sqlx=warn`, and `RUST_LOG=info,tower_http=debug,sqlx=warn` brings the request lines back.
