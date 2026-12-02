---
name: starlex
description: Read EPUBs, navigate the active Starlex reading session, and manage anchored metadata.
---

# Starlex

- Run `starlex ls --json` to discover book IDs and active sessions.
- Run `starlex read --json` to see the current location, selected text, and visible passage.
- Run `starlex read BOOK --toc --json` for the table of contents or `starlex read BOOK --chapter N --md` for a chapter.
- Run `starlex read BOOK -q QUERY --limit 10 --json` to find anchor locations.
- Run `starlex go CHAPTER:BLOCK:WORD --session ID --json` to move a reader. Chapter numbers and TOC titles also work. Numeric anchors are zero-based.
- Run `starlex meta list --book BOOK --kind highlight --json` to find highlights.
- Run `starlex meta add --book BOOK --kind highlight --start C:B:W --end C:B:W --text TEXT --note NOTE --json` to save a highlight.
- Use `--data JSON` for arbitrary metadata objects. Use `starlex meta edit ID` with updated fields or `starlex meta rm ID` to delete a record.

The terminal reader and other devices stay synchronized when they use the same Starlex server.
