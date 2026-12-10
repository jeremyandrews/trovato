-- Grant `use page builder` to every role that can already create or edit
-- content, so no existing site loses the ability to edit a layout on upgrade.
-- Forward-only migration; no rollback.
--
-- Until this release the kernel checked `use page builder` only when the
-- editor previewed a component: the item form gave every page builder field
-- the editor, the component list answered anyone, and a save took whatever
-- layout it was sent. The kernel now checks it on all three, whether or not
-- `trovato_page_builder` is enabled. Without this grant, every role that
-- edited a layout yesterday would see it read only tomorrow, because of a
-- permission that was not enforced when the site was configured.
--
-- The selection is every role holding `create content`, `edit own content`,
-- `edit any content`, a per-type create permission (`create % content`), a
-- per-type edit permission a plugin declares in that shape (`edit % content`),
-- or the kernel's per-type edit permissions (`edit own <type>`,
-- `edit any <type>`, for every type the site has). A role that could put a
-- layout into the site is a role that could edit one before today. A role
-- whose edit access comes only from a plugin's own access rule is not
-- covered; UPGRADING.md says how to find and grant it.
--
-- **This is a one-time correction, not a rule.** Nothing in the kernel makes
-- any of those permissions imply this one afterwards: a role granted
-- `create content` from now on gets exactly that, and a site that wants it to
-- compose layouts grants this deliberately, at the permission grid or in a
-- `role.*.yml`.
--
-- Superusers (the `users.is_admin` column) need nothing here: they hold every
-- permission by the one bypass the kernel has.
--
-- `ON CONFLICT DO NOTHING` because a site may already have granted it by hand,
-- and because a migration that cannot be re-run on a restored database is a
-- migration that fails at the worst moment.
INSERT INTO role_permissions (role_id, permission)
SELECT DISTINCT role_id, 'use page builder'
FROM role_permissions
WHERE permission IN ('create content', 'edit own content', 'edit any content')
   OR permission LIKE 'create % content'
   OR permission LIKE 'edit % content'
   OR EXISTS (
       SELECT 1 FROM item_type
       WHERE permission IN ('edit own ' || type, 'edit any ' || type)
   )
ON CONFLICT DO NOTHING;
