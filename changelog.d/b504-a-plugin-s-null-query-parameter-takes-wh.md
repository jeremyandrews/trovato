A `null` parameter of a plugin's raw query now takes the type its column needs,
so `WHERE flag = $1` or `INSERT ... VALUES ($1)` accepts `null` on a boolean, an
integer or a timestamp and a plugin no longer writes `$1::boolean` for it. Every
null was bound as text, which Postgres will not compare with another type. A
statement that ran with a null before means what it did: only where Postgres
refuses the text null does it infer the type from the statement. A parameter
tested as `$1 IS NULL` still needs a cast unless it is text, because Postgres
infers no type there.

A pointer or length a plugin hands the kernel is checked before it is used, so a
bad one fails that call instead of panicking the server. Guest offsets were cast
from signed 32 bit integers and added without an overflow check, so an allocator
or a host call that passed `-1` overflowed the sum. Every guest offset now goes
through one range check.
