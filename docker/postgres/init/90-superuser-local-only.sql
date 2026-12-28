-- The last file: the superuser loses its password, so nothing can log in as it
-- over the network. Inside the container it still can, without one:
--
--   docker compose exec postgres psql -U trovato_superuser -d trovato
ALTER ROLE CURRENT_USER PASSWORD NULL;
