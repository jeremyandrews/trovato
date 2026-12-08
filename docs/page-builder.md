# Page builder

The page builder lets an editor compose a page from sections (a hero, text
blocks, calls to action, columns and more) in a visual editor. The
`trovato_page_builder` plugin is enabled on a fresh install and provides the
**Landing page** content type.

## Composing a Landing page

Select **Landing page** on the add content screen. Enter a title and compose
the required **Page layout** from components such as Hero, Text block and Call
to action, then save. The published page shows the layout without a field
label.

## A layout on another content type

Open the content type's field list and choose **Page layout (page builder)**
in the add field form. The choice is offered while the plugin is enabled; a
page builder field added earlier keeps working when the plugin is disabled.

## Who may edit a layout

Changing a layout takes the **use page builder** permission, granted on the
People permissions screen. The kernel checks it on the item form, the
component list the editor loads and every write (the item form, tools and
imports alike), whether or not the plugin is enabled. Editing the item also
takes the ordinary edit permission.

An editor who may edit the item but not its layout sees the layout as a read
only box ("You do not have permission to edit this layout.") and can still
change the title and other fields: the stored layout is kept. A tool write
that changes the layout without the permission is refused with an error on the
field; one that leaves the layout out, or sends it unchanged, keeps it.

To let an author create, edit and publish their own Landing pages, grant
**create landing_page content**, **edit own landing_page**, **use page
builder** and **publish content**.

## Upgrading

A site that recorded the plugin as disabled keeps it disabled. The upgrade
grants **use page builder** once to every role that could already create or
edit content, so no role loses a layout it could edit before; see
[UPGRADING.md](../UPGRADING.md#page-builder-access).
