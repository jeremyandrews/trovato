<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/png/trovato-lockup-white-2000w.png">
    <img src="assets/brand/png/trovato-lockup-2000w.png" alt="Trovato" width="440">
  </picture>
</p>

<p align="center">A content management system written in Rust.</p>

Trovato stores every item as one row. The fields an item type adds go in a JSONB column on that row, so loading an item with twenty fields is one indexed query, and adding a field needs no schema change. Everything is an item, you add fields to any item type, you list content with Gather without writing SQL, and you extend it by implementing a few named taps.

Plugins are WebAssembly modules. Each one runs in its own sandbox for a single request, and it reaches nothing it has not declared: the manifest lists the host interfaces the plugin may import, and the kernel builds a linker that exposes those and no others. A plugin that declares nothing gets nothing. There is no filesystem at all: the runtime hand-writes five WASI stubs and opens no directories, so a plugin that asks to write a file gets `ENOSYS`. There is no path from one plugin's memory into another's.

Content is stored in PostgreSQL as JSONB, so a content type with twenty fields is one row with one JSONB column rather than twenty tables. Queries are built with Gather, a type-safe query engine with a visual builder, filling the role Views did. Content staging and revisions belong to the migration that creates content rather than being added on top of it: every item carries a stage, and every save writes a revision.

## Why "Trovato"

Trovato is Italian for "found." The mark is a lowercase t with a terracotta dot resting in the curve of its foot.

## Status

<!-- version:begin -->
Trovato is at 0.108.0, working toward 1.0. The plugin contract is frozen; the version number is pre-1.0 because the CMS around it is not finished yet.
<!-- version:end -->

The remaining work before 1.0 is reviewing the security findings from private development, triaging dependency advisories, and finishing the admin interface. Some things are deliberately not done: there is no plugin registry and no package format, so a plugin is built and installed from a directory on disk; lenses, vote kinds and a few other settings are set by config import rather than by forms; semantic search compares vectors exactly, with no approximate index; and migrations only move forward.

[KNOWN-ISSUES.md](KNOWN-ISSUES.md) lists the main ones, and [ROADMAP.md](ROADMAP.md) says what happens to them.

## Quick start

Docker starts the kernel, PostgreSQL and Redis together. No Rust toolchain needed.

```
git clone https://github.com/jeremyandrews/trovato
cd trovato
cp .env.example .env
docker compose --profile full up
```

Open http://localhost:3001 and follow the installer. The `full` profile is what starts the Trovato container; without it, `docker compose up` brings up PostgreSQL and Redis alone, which is what you want when running the server natively on port 3000.

This runs the newest release. For the newest build of `main` instead, put `TROVATO_TAG=nightly` in `.env`. PostgreSQL and Redis answer on this machine only; [Docker development](docs/docker-development.md#opening-a-database-port) says how to open one on purpose.

To build from source, see [INSTALL.md](INSTALL.md).

## Download your account data

Sign in and open **My account**, then **Request my data archive**. You can request one archive per hour. Return to this page to see its status. If your account has an email address and the site sends mail, you will also receive a notice linking to the page.

Download all numbered parts to the same folder and open the first volume in 7-Zip. A single upload can span several parts. The ZIP contains your account JSON, your uploaded files and a manifest with each file’s starting part, path, size and SHA 256 digest. The manifest identifies uploads whose bytes were missing. The default part limit is 256 MiB and the default download window is 168 hours from completion. Operators can adjust these with `DATA_EXPORT_PART_MAX_BYTES` and `DATA_EXPORT_RETENTION_HOURS`.

For accounts with fewer than 1,000 items and no uploaded files, the direct JSON download is available at `/user/data-export.json`. Larger accounts use the archive page at `/user/data-export`.

## Documentation

Start with [Building Your First Site](docs/building-your-first-site.md), then the [Plugin Development Guide](docs/plugin-development.md). The [docs/design](docs/design/) directory covers how each part works, and [Terminology](docs/design/Terminology.md) defines the words Trovato uses.

See [Page builder](docs/page-builder.md) for composing Landing pages and granting layout access.

## License

Dual licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

## How it's built

Trovato is written with substantial AI assistance, under my direction and review. Contributions are welcome on the same basis; see [CONTRIBUTING.md](CONTRIBUTING.md).
