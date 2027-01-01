# Building Your First Site with Trovato

This guide walks through setting up a traditional website with pages, blog posts, and navigation using a fresh Trovato installation.

## 1. Run the Installer

Start the kernel and run the installer as the tutorial describes in [Part 1, Step 1: Run the kernel](tutorial/part-01-hello-trovato.md#step-1-run-the-kernel). Part 1 then goes on to your own content type, a gather, a URL alias and a pathauto pattern ([Step 2: A content type](tutorial/part-01-hello-trovato.md#step-2-a-content-type)). This guide needs none of that: it uses the content types a fresh site already has.

## 2. Create a Home Page

1. Log in and go to **Admin > Content > Add Content > Basic Page**
2. Enter a title like "Welcome to My Site"
3. Add body content describing your site
4. Check **Published**, and under **Publishing options** check **Promoted to front page** (the fieldset appears only for a user with `administer content` or `publish content`)
5. Save the page

To make this the dedicated front page:
- Note the item URL (e.g., `/item/01234567-...`)
- Set it under **Configuration > Site settings** (`/admin/config/site`), in the **Front page** section, as **Default front page**.

For a scripted setup, the same setting is a file named `variable.site_front_page.yml`
in the directory `trovato config import <dir>` reads (every file in that
directory, not one at a time):

```yaml
key: site_front_page
value: /item/01234567-...
```

The front page is not limited to an item. Any path this site serves can be the front page: a gather route such as `/conferences`, a plugin route, an aliased path. The settings form and the same file take the same value either way:

```yaml
key: site_front_page
value: /conferences
```

`/` then answers with exactly what that path renders, with the address bar unchanged and no redirect: the request is served as the configured path, through the same routes and the same access checks, so a paged listing pages through `/?page=2` and its filters work as query strings on `/`. A visitor who may not see the target gets what they would get at the target: a 403 "Access denied" page, with a sign-in form when the browser is signed out (a JSON caller gets a 401). The page carries `<link rel="canonical">` to `/`, and the target path still works at its own address. The path must be local (absolute, with no scheme and no host), so a front page can never point off-site, and the settings form refuses a path the site answers 404 for. If the target later disappears (a deleted item, a removed gather), `/` shows the default listing below and logs one warning.

The front page path is cached in memory. Saving it in the settings form, or importing it with `trovato config import`, takes effect at once on every server.

If no front page is configured, the home page (`/`) automatically shows all promoted published content.

## 3. Create an About Page

1. Go to **Admin > Content > Add Content > Basic Page**
2. Title: "About Us"
3. Add your about content
4. Check **Published**
5. Save the page

Now add a URL alias so visitors can access it at `/about`:
- Edit the page and enter `/about` in the **URL Alias** field
- Save

Visit `http://localhost:3000/about` to see the page rendered with the site header, navigation, and footer. To change the page you are looking at, click **Edit** in the bar above it: whoever may edit or translate a page sees that bar, and visitors do not.

## 4. Write Blog Posts

1. Go to **Admin > Content > Add Content > Blog Post**
2. Enter a title and body content
3. Check **Published**
4. Save

Repeat to create several blog posts. Each post renders with the blog template showing the title, publication date, and body content.

## 5. Visit the Blog Listing

Navigate to `http://localhost:3000/blog` to see all published blog posts in reverse chronological order. The listing includes:

- Post titles linking to the full article
- Publication dates
- Body text previews
- Pagination (10 posts per page by default)

The `/blog` URL is automatically set up as an alias for the `blog_listing` Gather view.

## 6. Navigation

Navigation appears automatically in the site header. Out of the box you'll see:

- **Home**, linking to `/`
- **Blog**, linking to `/blog` (registered by the blog plugin for anyone with `access content`)

A top-level menu entry from any plugin appears in the navigation bar, sorted by weight, for every visitor who may see it. Once the site has a `main` menu (built under **Admin > Structure > Menus**), the header draws that menu instead of the plugin entries.

A link in a menu leads to **A page of this site**, picked by the beginning of its title and followed when its address changes, or to **A path or web address**. A link you make in the **Menu settings** of a page's own form leads to that page. To keep more about each link, add fields behind **Fields of menu links** on the list of menus. A link that has no value yet for a field you made required is asked for it the next time its own form is saved.

The navigation also shows account links:
- **Logged in as {name}**, **Profile** and **Logout** for signed-in users, and **Admin** for those who may use the admin area
- **Login** for anonymous visitors
- any plugin entries registered under `/user`, and the site's `account` menu

Four more menus are ready and show from their first link: **Social links**, **Legal** and **Utility** in tiles of their own, and **Footer**. [Regions and tiles](regions.md#menus) says where each goes and how to make a menu of your own.

## 7. Documentation sites

A project's manual is a menu of pages read in order. Trovato turns any menu
into a manual with three tiles, so a reader of one of its pages sees where
they are, what comes next, and what is on the page.

1. Make a menu for the manual: open **Admin > Structure > Menus**, choose
   **Add menu**, and call it `docs` or anything else. Add a link to each page in reading order. A link under another
   link makes a second level. A hidden link is left out.
2. Under **Admin > Structure > Tiles**, add three tiles of the type **Menu**,
   each naming that menu, with **Show as** set to:
   - **Docs tree**: the whole menu as a nested list, the page being read
     marked and the sections around it open (we suggest the Sidebar);
   - **On this page**: links to the page's second and third level headings,
     shown when it has at least three (we suggest the Second sidebar);
   - **Previous and next links**: the pages before and after this one in the
     menu's order (we suggest Content bottom).

Each tile shows only on a page its menu links to, by the page's address or
its `/item/...` path, so every other page looks as it did. The labels
("Documentation", "On this page", "Previous", "Next") come from the
interface translations, and on a translated page the menu shows the words you gave
its links in that language, or the pages' translated titles. Everything works
without scripts: the sections of the
tree are `<details>` a reader opens and closes.

Every second and third level heading of a page gets an `id` from its words
(`## Getting started` becomes `#getting-started`), so you can also link to a
section from anywhere. A heading that already has an `id` keeps it.

A theme may place these tiles for you the first time it is chosen as the
site's theme; moving or removing one is remembered, and switching themes
never puts it back.

## Template Customization

The site-wide layout is `templates/page.html`, a content type's item template is `templates/lens/full--{type}.html` (so `full--page.html` and `full--blog.html`), the item page's `full` lens, the blog listing is `templates/gather/query--blog_listing.html`, and the default front page (the promoted listing) uses `templates/page--front.html`; a configured front page uses the layout of the path it is configured as. Templates resolve from most specific to least, so a blog post checks `elements/item--blog--{uuid}.html`, `lens/full--blog--{uuid}.html`, `elements/item--blog.html`, `lens/full--blog.html`, `elements/item.html`, then `lens/full.html`: a theme's `elements/item*` file wins at each level. Override one by creating a more specific file in `templates/`. [Part 3, Step 1: Which file draws what](tutorial/part-03-look-and-feel.md#step-1-which-file-draws-what) covers the full suggestion order and where the kernel looks for templates.
