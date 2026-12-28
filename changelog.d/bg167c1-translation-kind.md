The kernel has an item kind and an item type named `translation`, for the words of an item in another language, with an access rule that follows the original (`access::translation`, theorems in `verification/`). No translation is stored in it yet. Check for a type of that name before you upgrade, and rename it first ([UPGRADING](UPGRADING.md) has the statements).
The database now refuses a comment that is on no item, and an item of another kind that is on one.
A form submission can no longer be translated, by an administrator either, as a comment cannot.
The indexes of `item` that only serve listings are rebuilt without translations, and content has one by date (`idx_item_content_created`).
A config import refuses a file that would turn the kernel's own item types (`comment`, `menu_link`, `translation`) into types of another kind.
