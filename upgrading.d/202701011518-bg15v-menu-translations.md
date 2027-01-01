## Menu links show their own translations, and no title of a closed page

**Who this affects:** a site with more than one language and the content translation plugin
on. Every other menu link looks as it did the day before.

**Words of a link that were saved before show now.** This is only for a site that ran a build
of `main` in which menu links are items: no screen led to the words, but the address
`/admin/content/<id>/translate`, a tool or a plugin could save some. Words in the
default language, of a link that was written in another one, show now too. This lists them
all:

```sql
SELECT s.machine_name AS site, l.menu_name AS menu, l.title AS link,
       t.language, t.title AS words
FROM item l
JOIN item t ON t.host_id = l.id AND t.kind = 8 AND t.status = 1
JOIN tenant s ON s.id = l.tenant_id
WHERE l.kind = 7
ORDER BY 1, 2, 3, 4;
```

To take words away, open **Translate** beside the link on the page of its menu.

**A link shows the translated title of its page only to people who may see the page.**
Until now everybody was shown it, also when the page was not published or was in a private
group. They are shown the text of the link now. In a few cases the site cannot tell without
asking the database, which no page does for its menus, and then people who may see the page
are shown the text of the link as well:

- a page in a group that is not open to every visitor and every member, for everybody but
  administrators;
- a page in more than four groups, for people who are signed in;
- on a site with a plugin that decides who may see an item (the blog plugin is one), a page
  that is not published, and any page for people who see it by another permission than
  `access content`;
- a page that is not on Live, and a media item or another item that is no page.

On a site whose visitors do not have `access content`, every link named after its page shows
them its own text. The statement below does not list those links.

After the upgrade, this finds the other links that may show other words than before:

```sql
SELECT DISTINCT s.machine_name AS site, l.menu_name AS menu, l.title AS link,
       t.language, t.title AS was_shown
FROM item l
JOIN tenant s ON s.id = l.tenant_id
JOIN item p ON p.tenant_id = l.tenant_id AND p.title = l.title AND p.kind <> 7
 AND (p.id::text = l.fields->'link'->>'target_item'
      OR regexp_replace(l.fields->'link'->>'uri', '[?#].*$', '') = '/item/' || p.id
      OR EXISTS (
        SELECT 1 FROM url_alias a
        WHERE a.tenant_id = l.tenant_id AND a.source = '/item/' || p.id
          AND a.alias = regexp_replace(l.fields->'link'->>'uri', '[?#].*$', '')))
JOIN item t ON t.host_id = p.id AND t.kind = 8 AND t.status = 1
WHERE l.kind = 7
  AND (p.status <> 1 OR p.kind <> 0
       OR p.stage_id <> '0193a5a0-0000-7000-8000-000000000001'
       OR p.type IN (SELECT machine_name FROM group_type)
       OR EXISTS (SELECT 1 FROM group_relationship g
                  WHERE g.kind = 'content' AND g.target_type = 'item' AND g.target_id = p.id))
  AND NOT EXISTS (SELECT 1 FROM item w WHERE w.host_id = l.id AND w.kind = 8
                  AND w.status = 1 AND w.language = t.language)
ORDER BY 1, 2, 3, 4;
```

**What to do:** nothing has to be done. To show such a link in a language, translate the
link itself: its own words are shown to everybody who sees the link.
