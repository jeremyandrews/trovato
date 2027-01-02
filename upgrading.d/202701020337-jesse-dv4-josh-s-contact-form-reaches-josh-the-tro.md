## A hosted site with its own email address now receives its own contact mail

**Who this affects:** a `host` mode network where a site has set its own
**Site email** and runs a plugin that mails the site's address, such as the
contact form (`trovato_contact`). Until now that mail went to the network's
address whichever site it was sent from; from this release it goes to the
site's own address. A site with no address of its own still mails the
network's, as before. The notice of a new account made on a site goes to the
site's address the same way.

**What to do:** nothing, unless the network's owner relied on reading the
sites' contact mail. To see which sites have an address of their own:

```sql
SELECT t.machine_name, c.value FROM site_config c
JOIN tenant t ON t.id = c.tenant_id
WHERE c.key = 'site_mail' AND c.tenant_id <> '00000000-0000-0000-0000-000000000000';
```

A contact message now also carries the visitor's address as its Reply-To.
