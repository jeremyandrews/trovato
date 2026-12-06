Two intermittent test failures are fixed at their causes; only tests changed.

`file_field_reference_test`'s multi value gallery test served a published
file as a 404 because two tests in the same file ran the global temporary file
cleanup with a cutoff of now. It deleted, row and bytes, uploads that other
tests running at the same time had not referenced yet. Those tests now sweep
only files older than an hour (their own are backdated two) and each checks
that a minute old upload survives its sweep. Two other tests dated their
temporary rows to 1970, inside every cutoff; they now date them the current
time or a minute back.

`mail_slot_test`'s chain test failed with `AddrInUse` because
`SmtpSink::free_port` bound port 0, closed the socket, and the sink bound the
number again later, so another test could take it in between. A test now holds
a `ReservedPort` (`trovato_test_utils::ports`) from the moment it picks a port:
it closes every connection, as a server that is down, until a server takes over
the same socket. `free_port` is gone, and the mail, Redis and PostgreSQL ports
that stand for a server that is down hold one too. A `trovato serve` child
that the test never connects to binds `PORT=0`; one it must reach still gets a
released port, because the child binds the port itself.
