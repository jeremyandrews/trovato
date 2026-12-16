Fixed: a menu link saved while a page was rendering could leave the old menu
on the front page for up to five minutes. The render's read of the menus
could be stored after the save cleared the cache. A fill now stores only if no
clear happened since it began, which also fixes the flaky
`item_form_menu_test::the_item_form_puts_the_item_in_the_main_menu`.
