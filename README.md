# Starlex

Starlex is a Retina EPUB reader for terminals that support Kitty Graphics and a CLI for reading across devices. <https://starlex.dev>

Build with Rust 1.100.0 and the sibling Starlex API checkout at `../../api/oss`.

```sh
cargo install --locked --path .
starlex path/to/book.epub
starlex --books-dir ~/Books/epub
starlex ls --json
starlex read BOOK --toc
starlex go 1:0:0
starlex skill setup
```

Use arrows, scroll, or swipe to turn pages. Drag across words and press H to save a highlight. Use +/− or control-scroll to zoom. A pinch works when the terminal translates it to control-scroll. Open a book from the library to keep highlights and reading position across launches. A direct file opens in standalone mode.

Starlex starts an embedded server when the configured local server is unreachable. For cross-device reading, prepare the database with `mise run migrate` in the Starlex data repository, then run `starlex serve --books-dir ~/Books/epub --db-path PATH`. Point each device at the same server. Configure the CLI with `--server`, `--token`, their `STARLEX_SERVER` and `STARLEX_TOKEN` environment variables, or `~/.config/starlex/config.toml`.

Licensed under MIT.
