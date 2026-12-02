# Starlex

Starlex is a Retina EPUB reader for terminals that support Kitty Graphics and a CLI for reading across devices.

## Install

With Cargo:

```sh
cargo install starlex
```

Download pre-built binaries from [GitHub Releases](https://github.com/r2d4/starlex/releases).

## Quickstart

| Command | What it does |
| --- | --- |
| `starlex book.epub` | Open a local EPUB in standalone mode. |
| `starlex` | Open your library or resume reading. Use `starlex open --home` to go directly to the Home shelf. |
| `starlex serve` | Start a headless Starlex server. |
| `starlex skill setup` | Install the Starlex skill for AI coding agents. |

The Home shelf uses Retina Kitty Graphics to display a **Continue Reading** section and a grid of book covers. Inside a book, press `/` for Spotlight search or `t` for the Retina Table of Contents. Open a book from the library to save highlights and reading position across launches.

For cross-device reading, prepare the database with `mise run migrate` in the Starlex data repository, then run `starlex serve --books-dir ~/Books/epub --db-path PATH`. Point each device at the same server using `--server` and `--token`, the `STARLEX_SERVER` and `STARLEX_TOKEN` environment variables, or `~/.config/starlex/config.toml`.

## CLI commands

| Command | What it does |
| --- | --- |
| `open` | Open an EPUB, show the Home shelf, or resume reading. |
| `serve` | Run a headless Starlex server. |
| `ls` | List books and active reading sessions. |
| `read` | Read a passage or chapter, show the table of contents, or search a book. |
| `go` | Move a reading session to a new location. |
| `meta` | Manage highlights, notes, and other anchored metadata. |

Run `starlex skill setup` to install the agent skill. The skill calls `starlex __internal skill` for the guide that matches the installed binary.

## Related projects

- [Starlex API](https://github.com/r2d4/starlex-api)
- [Starlex data](https://github.com/r2d4/starlex-data)
- [Starlex API specification](https://github.com/r2d4/starlex-api-spec-in)
- [Starlex website](https://starlex.dev)

## License

[MIT](LICENSE)
