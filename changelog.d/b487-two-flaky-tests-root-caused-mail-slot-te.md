Two intermittent test failures are fixed at their causes; nothing outside the
test tree changed.

`file_field_reference_test::multi_value_file_field_is_served_with_its_published_item`
answered a published file with a 404 because two tests in the same target ran
the temporary file cleanup with a cutoff of now. The cleanup is global, so it
also deleted, row and bytes, any upload another test running at the same time
had made a second or more earlier and not yet referenced; the gallery item then
pointed at a file that no longer existed. Those tests now sweep only files
older than an hour, which their own backdated files are and no running test's
upload is, and a new test pins that a fresh upload survives that sweep.

`mail_slot_test::a_chain_falls_over_only_when_the_first_provider_is_certain_it_refused`
failed with `AddrInUse` because the shared SMTP sink fixture chose a port by
binding port 0, closing the socket, and binding the number again later, and any
other test could take the port in between. `SmtpSink::free_port` is gone. A
test now holds a `ReservedPort` (`trovato_test_utils::ports`) from the moment
it picks the port: it closes every connection, as a server that is down, until
`SmtpSink::start_on` takes over the same socket. Every other user of the
pattern in `mail_slot_test`, `mail_queue_test` and `zero_downtime_test` (a port
standing for a mail server, Postmark, Redis or PostgreSQL that is down) holds
one too. The ports `zero_downtime_test` hands to a `trovato serve` child keep
the old pattern, because the child binds the port itself.
