# Changelog

All notable changes to this project are listed here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.2.2] - 2026-12-25

Tested on 78 real PDFs. 0.2.1 crashed on 13 of them, this version reads all 78.

### Fixed

- PDFs with images could crash wfreq, because the pixels were read as page commands.
- Crashes on three kinds of fonts: Type 3 characters without a width, Type 1 fonts without an
  encoding, and embedded CFF fonts that list more characters than they contain.
- A PDF that crashes the parser no longer stops the whole run. Pages that can be read are still
  counted, with a warning about the others.
- Words in some PDFs were split into single letters, which made counts up to 1.9x too high.
- Words with ligatures, like "ﬁrst", are now counted together with "first".
- The last word of a PDF page is no longer joined to the first word of the next page.

### Changed

- Reading PDFs is about 2.7x faster on the files 0.2.1 could read.

### Added

- `benches/pdf.py` compares wfreq with `pdftotext` on a folder of PDFs.

## [0.2.1] - 2026-11-17

### Changed

- README is shorter: reference details and diagrams are in collapsible sections.
- New benchmark chart: time and peak memory against input size (4 to 35 MB),
  compared with `tr | sort | uniq -c | sort -rn`. `benches/compare.sh` reruns it
  and `benches/plot.py` draws it.

## [0.2.0] - 2026-10-27

### Changed

- **Breaking:** the command is now `wfreq` instead of `wordfreq`, matching the crate name.
  Install with `cargo install wfreq` and run `wfreq <FILES>...`.
- **Breaking:** the library is now `wfreq`, so imports change from `use wordfreq::...` to `use wfreq::...`.
- README header is a screenshot of real output; diagrams use the new name.

## [0.1.0] - 2026-10-27

First release, published on crates.io as `wfreq`. In this version the command is called `wordfreq`.

### Added

- Count the top N words in `.txt`, `.md`, `.pdf` and `.docx` files.
- Read several files at once, whole folders, subfolders with `-r`, and stdin with `-`.
- `--format plain|table|csv` output. The table draws a bar for each count.
- Filters: `--ignore-stop-words`, `-x/--exclude <FILE>`, `--min-len`, `--max-len`, `-i/--case-sensitive`.
- `-v/--verbose` stats on stderr: files read, total words, unique words, diversity ratio, time.
- Clear errors with the file path and the reason. With several files, a bad file is a warning and is skipped.
- Library API (`wfreq::core`, `parser`, `input`, `output`) with rustdoc on every public item.
- Unit, integration, property (proptest) and doc tests; criterion benchmarks.
- CI: fmt, clippy with warnings denied, tests, rustdoc and minimum Rust version 1.88.

[Unreleased]: https://github.com/yashksaini-coder/wordfreq/compare/v0.2.2...HEAD
[0.2.2]: https://github.com/yashksaini-coder/wordfreq/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/yashksaini-coder/wordfreq/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/yashksaini-coder/wordfreq/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/yashksaini-coder/wordfreq/releases/tag/v0.1.0
