# I tested my Rust CLI on 78 real PDFs and 13 of them crashed it

*Yash Saini, 25 December 2026. About a 14 minute read.*

[wfreq](https://github.com/yashksaini-coder/wfreq) is a small Rust command line tool that prints the most frequent words in `.txt`, `.md`, `.pdf` and `.docx` files. Version 0.2.1 had 48 passing tests, a clean clippy run and a benchmark where it beat the classic Unix pipeline.

Then I pointed it at a folder of 78 PDFs. It crashed on 13 of them, gave wrong counts on several more without a warning, and took more than twice as long as `pdftotext`.

This article covers every problem I found, the number behind each one and how I got it, the root cause, and the fix. Where things ended up:

| | wfreq 0.2.1 | wfreq 0.2.2 | pdftotext |
| --- | ---: | ---: | ---: |
| PDFs read | 65 of 78 | **78 of 78** | 78 of 78 |
| Word count within 2% of pdftotext | 59 | **75** | reference |
| Lowest word overlap with pdftotext, files it could read | 53.7% | **90.2%** | reference |
| Total time, the 65 files 0.2.1 could read | 79.6 s | **29.8 s** | 33.4 s |
| Total time, all 78 files | crashes | **37.1 s** | 52.1 s |

## Why my tests missed all of this

The repo had one real PDF in its test files, the Competitive Programmer's Handbook. It is a clean LaTeX document, and wfreq reads it well. Every PDF test I had was really a test of that one file.

A PDF is closer to a small program than to a text file. A page is a list of commands such as "use font F7", "move here" and "draw these character codes". Nothing in it has to say where a word starts or ends. Different tools (LaTeX, Chrome, InDesign, Word) write very different programs for pages that look the same, so one file from one tool says little about the rest.

## How I tested

### The files

78 PDFs: technical books, papers and short guides. Together they are 704 MB and 28,155 pages, from an 11 page guide to a 4,492 page book. I picked them because they were already on my disk, before I knew which ones would fail.

### The reference

A PDF has no answer key for "how many words are in here". I used `pdftotext` from [poppler](https://poppler.freedesktop.org/) as the reference, because it is mature, widely used, and read all 78 files.

To keep the comparison fair, both sides are counted by the same code:

```
wfreq -v book.pdf                       # wfreq reads the PDF and counts
pdftotext book.pdf out.txt
wfreq -v out.txt                        # pdftotext reads it, wfreq counts
```

Any difference then comes from reading the PDF, never from the definition of a word.

### The measurements

A script, [benches/pdf.py](https://github.com/yashksaini-coder/wfreq/blob/main/benches/pdf.py), runs each file in its own process, one at a time. It records:

- **Status**, from the exit code. 0 is fine, 1 is a clean error, 101 is a Rust panic.
- **Time**, the fastest of 3 runs. Other programs on the machine can only make a run slower, so the fastest one is the steadiest estimate.
- **Peak memory**, from `wait4`, which reports the highest memory use of that one process.
- **Total words**, compared with the reference.
- **Word overlap**, explained next.

Each run is limited to 120 seconds and 6 GiB, so one bad file cannot take the machine down.

### Why total words is not enough

Two tools can report the same total and disagree on every word. After the first round of fixes I added a stricter number, the overlap of the two word lists:

```python
# benches/pdf.py
def overlap(a, b):
    """Share of the words that both sides agree on, count by count (Dice), in percent."""
    return 200 * (a & b).total() / max(a.total() + b.total(), 1)
```

If one side has `large` 10 times and the other has it 8 times, they agree on 8. A score of 100% means every word has the same count on both sides.

### Finding causes

The script says which file fails. To learn why, I used three tools:

- Backtraces, to group crashes by the exact line that failed.
- A small probe program that walks through the PDF commands and prints the ones that look wrong.
- A custom output device for `pdf-extract` that logs the position and width of each letter.

I also wrote down what I expected before each check. Two of those guesses were wrong, and both are described below.

## The first result

wfreq 0.2.1 on the 78 files:

| Result | PDFs |
| --- | ---: |
| Word count within 2% of pdftotext | 59 |
| 2% to 6% off | 3 |
| More than 6% off (49.6% to 91.6% too many words) | 3 |
| Crashed | 13 |

wfreq reads PDFs with the [pdf-extract](https://crates.io/crates/pdf-extract) crate (0.12.1). Grouping the 13 crashes by line gave this:

| Where it panicked | PDFs | Cause |
| --- | ---: | --- |
| `pdf-extract` lib.rs:1634 | 7 | Problem 1 |
| `pdf-extract` lib.rs:1386, 1805 and 1824 | 3 | Problem 1 |
| `pdf-extract` lib.rs:865 | 1 | Problem 2 |
| `pdf-extract` lib.rs:835 | 1 | Problem 3 |
| `cff-parser` encoding.rs:197 | 1 | Problem 4 |

Six different lines, but only four causes.

## The problems

### Problem 1: image pixels were run as page commands (10 crashes)

**Symptom.** `index out of bounds: the len is 0 but the index is 0`, in the code that handles `CS`, the command that sets a colour space. `CS` needs a name before it, and here it had none.

**Evidence.** The probe printed the bytes around the bad command:

```
CS operands=0  first: p16/XObject I2 subtype=Image  streamlen=607548
raw = "CS\xffCS\xffCS\xffCS\xff"
```

That is a picture. As pixel data, `C` and `S` are just the numbers 67 and 83.

**Root cause.** The `Do` command draws a named object, which can be a *form* (more page commands) or an *image* (pixels). `pdf-extract` never checks which one it has. It decompresses the pixels and runs them as commands. Most images turn into nonsense that is ignored. In 10 books, the first pixels happened to spell a real command: `CS`, `c`, `v` or `y`.

**Fix.** Images hold no text, so replace every image with an empty form before extraction starts:

```rust
// src/parser/pdf.rs
Object::Stream(stream) if is_name(&stream.dict, b"Subtype", b"Image") => {
    *stream = Stream::new(dictionary! { "Subtype" => "Form" }, Vec::new());
}
```

### Problem 2: a Type 3 character with no width (1 crash)

**Symptom.** `missing width for 0`.

**Root cause.** A font lists widths for the codes from `FirstChar` to `LastChar`, here 32 to 121. The page used code 0. For most fonts `pdf-extract` falls back to a default width, but for Type 3 fonts (whose letters are small drawings) it panics.

**Fix.** Give all 256 codes a width, with 0 for the ones the font leaves out.

### Problem 3: a Type 1 font with no encoding (1 crash)

**Symptom.** `missing unicode map and encoding`.

**Root cause.** A Type 1 font can leave out its `Encoding` and rely on the table inside the embedded font file. `pdf-extract` reads that table, but if a code is missing from it, the fallback is the `Encoding` that is not there.

**Fix.** Add an empty `Encoding` to those fonts. The font's own table still comes first, and a missing code now gets a standard letter.

### Problem 4: more codes than glyphs (1 crash)

**Symptom.** `index out of bounds: the len is 0 but the index is 0`, this time inside `cff-parser`.

**Root cause.** The embedded font lists a character code but contains no glyph for it. The parser looks up the glyph without checking that it exists.

**Fix.** Try the lookup on each embedded CFF font first. If it fails, drop that font file and let the rest of the font description do the work. The other fonts in the document are not touched.

### Problem 5: one bad PDF threw away the whole folder

**Symptom.** Running wfreq on the folder gave exit code 101 and no results at all, even though 65 of the files were readable.

**Root cause.** This one was mine. `main.rs` already skips a bad file with a warning:

```rust
// src/main.rs
Err(e) if files.len() > 1 => eprintln!("warning: {e} (skipped)"),
```

That only handles an `Err`. A panic is a different path: it unwinds the stack and never becomes an `Err`.

**Fix.** Run the PDF library inside `catch_unwind` and turn a panic into a normal error. If a document fails, wfreq now goes page by page, keeps the text of the pages that work, and says how many did not:

```
warning: book.pdf: 1 of 300 pages could not be fully read
```

This is a safety net for bugs I have not met yet. With problems 1 to 4 fixed at the cause, none of the 78 files needs it.

### Problem 6: words split into single letters (4 books)

This is the worst one, because nothing failed. In one book the top words were `e` (9,209 times), `t` (8,448) and `a` (8,132).

| Book | 0.2.1 | pdftotext | Too many |
| --- | ---: | ---: | ---: |
| Book on language models | 168,509 | 87,960 | 91.6% |
| Book on C++ design | 211,540 | 117,809 | 79.6% |
| Book on finance | 134,604 | 89,958 | 49.6% |
| Book on retrieval | 112,934 | 110,234 | 2.4% |

**First guess, wrong.** `pdf-extract` keeps loaded fonts by name, and the name `F13` can mean a different font on the next page. If the wrong font were reused, the widths would be wrong. I extracted one book page by page with a fresh cache each time: 168,097 words against 168,097. The cache was already cleared per page.

**Evidence.** Many tools place each letter separately, so a reader has to decide from the gap between two letters if a new word starts. `pdf-extract` starts one when the gap is over 0.1 of the font size. I logged the gaps:

```
"m"|"a"  gap=0.550em   w=0.000
"a"|"x"  gap=0.550em   w=0.000
"x"|"_"  gap=0.550em   w=0.000
```

The gap is always 0.550, which is exactly the width of one letter in a monospace font, and the width `w` is 0. With no width, each letter looks like it is followed by a gap as wide as itself.

**Root cause.** The PDF format has two ways to list widths: `first [w1 w2 w3]`, or the short form `first last width` for a run of equal ones. This is how `pdf-extract` reads the short form:

```rust
// pdf-extract 0.12.1, src/lib.rs
let c_first = w[i].as_i64().expect("first should be num");
let c_last = w[i].as_i64().expect("last should be num");   // should be w[i + 1]
let c_width = as_num(&w[i]);                               // should be w[i + 2]
for id in c_first..c_last {
```

All three values come from the same place, so the range is empty and no width is stored. Monospace fonts use the short form the most, because all their letters are equally wide. That is why code samples suffered the most.

**Fix.** Rewrite the short form as the long one, which the library reads correctly.

| Book | Overlap before | Overlap after |
| --- | ---: | ---: |
| Language models | 59.5% | 99.6% |
| C++ design | 61.4% | 99.7% |
| Finance | 53.7% | 99.3% |
| Retrieval | 96.7% | 99.8% |

### Problem 7: "ﬁrst" and "first" were different words

**Symptom.** While comparing word lists I found `first` 55 times too few and `ﬁrst` 55 times too many in one book. They look the same here, but the second starts with a single character, U+FB01.

**Root cause.** Typesetting tools often join "fi", "fl" and "ff" into one glyph, called a ligature, and the PDF can store it as one character. 22 of the 65 readable books had them, up to 5,662 in one book. `pdftotext` splits them, wfreq did not.

**Fix.** Replace the 7 Latin ligatures with plain letters.

### Problem 8: words glued together across pages

**Symptom.** Counts like `kcontents`, `introductionchapter` and `35the`.

**Root cause.** `pdf-extract` decides on a new word from the position of the text alone, and carries that position over to the next page. If a page ends near where the next one starts, the last and first words are joined.

**Fix.** Write a space after every page. This corrected 17 of the 78 books, by a few words each. I only noticed it because I was checking that a speed change gave identical output, which is the next part.

## Speed against pdftotext

With the counts right, wfreq was still slower: 79.6 s against 35.9 s on the 65 files that 0.2.1 could read.

### Where the time went

The slowest file was the 4,492 page book, at about 11 seconds. I timed the parts:

| Part | Time |
| --- | ---: |
| Open the file | 0.12 s |
| Parse all page commands (2.4 million) | 0.85 s |
| Full extraction | 10.9 s |
| Full extraction with the fonts' character tables removed | 1.2 s |

About 90% of the time depended on the `ToUnicode` tables, which map codes in a font to real characters. The book has 16 fonts, but `pdf-extract` clears its font cache after every page, so it loaded and parsed them **19,595 times**.

### Second guess, also wrong

I assumed the tables were expensive because they are verbose, so I parsed each one once and wrote it back in a shorter form. The output was identical on all 78 files, and the slowest book went from 11 s to 20.8 s.

Timing the parser showed why. It costs about 1.6 µs per value, however short the value is, and my "shorter" form had more values. I deleted that code.

### What worked

The expensive part was loading a font again, so the fix had to be loading it less often. The cache is cleared between pages, but it is kept while a page draws a form. So wfreq builds new pages that each draw many of the original pages as forms:

```
before:  page 1 | page 2 | page 3 | ...        fonts loaded for every page
after:   joined page: draw 1, draw 2, draw 3   fonts loaded once
```

Fonts are cached by name, so this is only safe while a name keeps its meaning. Before adding a page, wfreq compares its font names with the ones in the current group, and starts a new group if any of them points to a different font.

To check it, I compared the full word list of every PDF before and after. 61 were identical. The other 17 differed only by the glued words from problem 8, which are now correct.

### The comparison

Fastest of 3 runs per file, both tools measured in the same session:

| All 78 files | wfreq 0.2.2 | pdftotext |
| --- | ---: | ---: |
| Total time | **37.1 s** | 52.1 s |
| Median time per file | **0.19 s** | 0.41 s |
| Slowest file | **3.5 s** | 6.7 s |
| Finished in under a second | **67** | 63 |
| Median peak memory | 35 MiB | **22 MiB** |
| Highest peak memory | 239 MiB | **69 MiB** |
| Words found | 7,400,105 | 7,397,005 |

How to read these numbers:

- **wfreq is faster on 64 of the 78 files.** `pdftotext` is faster on the other 14. The worst case is a 698 page maths book with 346 fonts, at 3.5 s against 0.7 s, where font names keep changing meaning and few pages can be joined.
- **pdftotext does more work.** It also works out columns and reading order. wfreq only needs words, so it can skip that. For readable text, `pdftotext` is still the better tool.
- **pdftotext uses less memory.** wfreq keeps the whole PDF in memory while it works.
- **The totals are 0.04% apart**, with a median word overlap of 98.9%.

### Where they still disagree

Three files are 2.7% to 5.3% off, and all three are full of formulas. For "x₁" one tool gives `x1` and the other gives `x` and `1`. There is no right answer for counting words in an equation, so I left it alone.

## Keeping it fixed

Each problem has a regression test. The books are copyrighted, so the tests build tiny PDFs in code that trigger the same bug. For problem 1 the image is six characters and three separators:

```rust
// src/parser/pdf.rs
// These bytes parse as the "CS" operator without its operand
let image = doc.add_object(Stream::new(
    dictionary! { "Type" => "XObject", "Subtype" => "Image" },
    b"CS\xffCS\xffCS\xff".to_vec(),
));
```

I wrote the tests for problems 1 to 7 before the fixes and ran them against the old code, to see them fail. One of them passed. My fake font for problem 4 did not trigger the bug, so I corrected the test until it panicked on the same line as the real book.

### Why the fixes are in wfreq

Most of these bugs belong to `pdf-extract` and `cff-parser`, and the best long term fix is there. A crate published on crates.io cannot ship a patched copy of a dependency through `[patch]`, so I had three options: wait for new releases, copy thousands of lines into wfreq, or correct the document in memory before the library sees it. The third one is a single file and works today.

A security review of the fixes also found places where a small hostile PDF could make the new code use a lot of memory or time, for example by listing thousands of huge width ranges. Those steps now have fixed limits, and the output on all 78 files is the same with them.

### Limits

- I found and fixed these bugs on the same 78 files, so "78 of 78" describes this set. Other PDFs can still fail, which is what the safety net is for.
- They are mostly English technical books. Scanned pages have no text to read, and right to left scripts are not tested.
- `pdftotext` is a reference, and it can be wrong too.
- All times are from one laptop (Intel Core i7-13620H, 23 GiB RAM, Linux 7.3.10, rustc 1.100.1, pdftotext 26.11.0).

## What I took from this

- **Test with files you did not choose.** One clean PDF gave me 48 green tests and hid eight problems.
- **A crash is the easy kind of bug.** The split words gave wrong answers with exit code 0. Only a second tool made them visible.
- **Measure before you optimise, and again after.** Both of my guesses were reasonable, and both were wrong.

## Try it

```
cargo install wfreq
wfreq book.pdf -n 20 --ignore-stop-words
```

To run the same test on your own PDFs (Linux, with python3 and poppler installed):

```
git clone https://github.com/yashksaini-coder/wfreq && cd wfreq
cargo build --release && python3 benches/pdf.py <folder>
```

If you have a PDF that wfreq reads badly, please [open an issue](https://github.com/yashksaini-coder/wfreq/issues).
