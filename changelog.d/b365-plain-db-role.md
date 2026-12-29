A new volume of `docker-compose.yml` and every CI job connect the kernel and the tests as a role that is not a superuser, as on AWS: `trovato` acts as the owner role `trovato_owner`, and the server's superuser is `trovato_superuser`. An existing volume keeps working; see `UPGRADING.md` for the commands that move it.

Fixed: where the kernel's database role acts as another role (`ALTER ROLE ... SET role`, as on AWS), an index that PostgreSQL is building shows its phase and percentage again, and a migration that gives up on a lock names the statement that holds it.
