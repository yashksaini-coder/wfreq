//! Reads PDF files with the `pdf-extract` crate.
//!
//! `pdf-extract` panics on, or misreads, some valid PDFs. [`repair`] changes the
//! loaded document so it never meets the cases we know about, and [`guarded`]
//! catches the panics we do not know about yet. [`join_pages`] makes it faster.

use crate::error::CliError;
use pdf_extract::{
    Dictionary, Document, Object, ObjectId, OutputError, PlainTextOutput, Stream, dictionary,
    output_doc, output_doc_page,
};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::Once;

pub fn parse(file_path: &Path) -> Result<String, CliError> {
    let parse_error = |reason| CliError::Parse {
        path: file_path.to_path_buf(),
        reason,
    };

    let mut doc = guarded(|| {
        let mut doc = Document::load(file_path)?;
        // Many PDFs are encrypted with an empty password, only to restrict printing or editing
        if doc.is_encrypted() {
            doc.decrypt("")?;
        }
        Ok(doc)
    })
    .map_err(parse_error)?;
    repair(&mut doc);
    let root = doc.trailer.get(b"Root").cloned();
    join_pages(&mut doc);

    let mut text = String::new();
    if guarded(|| output_doc(&doc, &mut PlainTextOutput::new(&mut text))).is_err() {
        // Something on one page failed: go page by page to keep the text of the others.
        // ponytail: each call lists all the pages again, so this is quadratic in the page
        // count. Fine for a fallback; build a one-page document per call if it gets slow.
        text.clear();
        if let Ok(root) = root {
            doc.trailer.set("Root", root);
        }
        let pages = doc.get_pages();
        let mut last_error = None;
        let mut failed = 0;
        for page in pages.keys() {
            let read =
                guarded(|| output_doc_page(&doc, &mut PlainTextOutput::new(&mut text), *page));
            if let Err(reason) = read {
                failed += 1;
                last_error = Some(reason);
            }
            text.push('\n');
        }
        if let Some(reason) = last_error {
            if failed == pages.len() {
                return Err(parse_error(reason));
            }
            eprintln!(
                "warning: {}: {failed} of {} pages could not be fully read",
                file_path.display(),
                pages.len()
            );
        }
    }
    Ok(expand_ligatures(&text))
}

/// Runs `f` and turns a panic inside it into an error, without printing the panic.
fn guarded<T>(f: impl FnOnce() -> Result<T, OutputError>) -> Result<T, String> {
    thread_local!(static QUIET: Cell<bool> = const { Cell::new(false) });
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let default = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if !QUIET.get() {
                default(info);
            }
        }));
    });

    QUIET.set(true);
    let result = panic::catch_unwind(AssertUnwindSafe(f));
    QUIET.set(false);
    match result {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(panic) => Err(panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("the PDF library failed")
            .to_string()),
    }
}

/// The most widths to write out for one document. Real files need a few thousand; without
/// a limit, a tiny broken or hostile file could ask for billions.
const MAX_EXPANDED_WIDTHS: usize = 1 << 20;

/// Rewrites the parts of a PDF that `pdf-extract` cannot handle.
fn repair(doc: &mut Document) {
    let ids: Vec<_> = doc.objects.keys().copied().collect();
    let mut budget = MAX_EXPANDED_WIDTHS;
    for id in ids {
        // Taken out while it is changed, so the rest of the document can still be read
        let Some(slot) = doc.objects.get_mut(&id) else {
            continue;
        };
        let mut object = std::mem::replace(slot, Object::Null);
        repair_object(doc, &mut object, &mut budget);
        doc.objects.insert(id, object);
    }
}

fn repair_object(doc: &Document, object: &mut Object, budget: &mut usize) {
    match object {
        Object::Array(items) => items.iter_mut().for_each(|o| repair_object(doc, o, budget)),
        Object::Dictionary(dict) => {
            dict.iter_mut()
                .for_each(|(_, o)| repair_object(doc, o, budget));
            repair_font(doc, dict, budget);
        }
        // pdf-extract runs everything a page draws as page commands, even the pixels of
        // an image. Images hold no text, so swap each one for an empty drawing.
        Object::Stream(stream) if is_name(&stream.dict, b"Subtype", b"Image") => {
            *stream = Stream::new(dictionary! { "Subtype" => "Form" }, Vec::new());
        }
        Object::Stream(stream) => {
            stream
                .dict
                .iter_mut()
                .for_each(|(_, o)| repair_object(doc, o, budget));
        }
        _ => {}
    }
}

fn repair_font(doc: &Document, font: &mut Dictionary, budget: &mut usize) {
    let subtype = font.get(b"Subtype").and_then(Object::as_name);
    match subtype.unwrap_or_default() {
        b"CIDFontType0" | b"CIDFontType2" => expand_width_ranges(doc, font, budget),
        b"Type3" => fill_type3_widths(doc, font),
        b"Type1" | b"MMType1" => add_missing_encoding(doc, font),
        _ => {}
    }
}

/// Widths come as `first [w1 w2 ...]` or `first last w`. pdf-extract reads the second
/// form as an empty range, so those letters get no width and every one of them looks
/// like a separate word. Rewrite it as the first form.
fn expand_width_ranges(doc: &Document, font: &mut Dictionary, budget: &mut usize) {
    let Some(old) = resolve(doc, font, b"W").and_then(|w| w.as_array().ok()) else {
        return;
    };
    let old: Vec<&Object> = old.iter().map(|o| deref(doc, o)).collect();
    let mut new: Vec<Object> = Vec::new();
    let mut has_ranges = false;
    let mut rest = &old[..];
    loop {
        rest = match rest {
            [first, Object::Array(widths), tail @ ..] => {
                if let Ok(first) = first.as_i64()
                    && widths.len() < *budget
                {
                    *budget -= widths.len() + 1;
                    let number = |o| match deref(doc, o) {
                        width if is_number(width) => width.clone(),
                        _ => Object::Integer(0),
                    };
                    let widths: Vec<Object> = widths.iter().map(number).collect();
                    new.extend([first.into(), widths.into()]);
                }
                tail
            }
            [first, last, width, tail @ ..] => {
                has_ranges = true;
                // Codes have at most 16 bits. A range over the limit gets the default width.
                if let (Ok(from @ 0..=0xffff), Ok(to @ 0..=0xffff)) =
                    (first.as_i64(), last.as_i64())
                    && let Ok(count) = usize::try_from(to - from + 1)
                    && count < *budget
                    && is_number(width)
                {
                    *budget -= count + 1;
                    new.extend([from.into(), vec![(*width).clone(); count].into()]);
                }
                tail
            }
            _ => break,
        };
    }
    if has_ranges {
        font.set("W", new);
    }
}

/// pdf-extract panics when a Type 3 font uses a character outside `FirstChar..=LastChar`.
/// Give all 256 characters a width: 0 for the ones the font leaves out.
fn fill_type3_widths(doc: &Document, font: &mut Dictionary) {
    let first = resolve(doc, font, b"FirstChar").and_then(|o| o.as_i64().ok());
    let mut widths = vec![Object::Integer(0); 256];
    if let Some(old) = resolve(doc, font, b"Widths").and_then(|w| w.as_array().ok()) {
        let first = first.and_then(|f| usize::try_from(f).ok()).unwrap_or(0);
        for (slot, width) in widths.iter_mut().skip(first).zip(old) {
            let width = deref(doc, width);
            if is_number(width) {
                *slot = width.clone();
            }
        }
    }
    font.set("FirstChar", 0);
    font.set("LastChar", 255);
    font.set("Widths", widths);
}

/// A Type 1 font may leave out `Encoding` and use the one inside its font file.
/// pdf-extract then panics on a character it finds in neither place, so add an empty
/// encoding for it to fall back on. It still prefers the font's own table.
fn add_missing_encoding(doc: &Document, font: &mut Dictionary) {
    let descriptor = resolve(doc, font, b"FontDescriptor").and_then(|d| d.as_dict().ok());
    // Older Type 1 font files are read correctly, and an Encoding would override them
    let has_type1_file = descriptor.is_some_and(|d| d.has(b"FontFile"));
    let without_file = descriptor.filter(|d| has_broken_cff(doc, d)).map(|d| {
        let mut d = d.clone();
        d.remove(b"FontFile3");
        d
    });

    if let Some(descriptor) = without_file {
        font.set("FontDescriptor", descriptor);
    }
    if !font.has(b"Encoding") && !has_type1_file {
        font.set(
            "Encoding",
            dictionary! { "Differences" => Vec::<Object>::new() },
        );
    }
}

/// True if reading the embedded CFF font would panic, for example because its encoding
/// lists more characters than the font has glyphs.
fn has_broken_cff(doc: &Document, descriptor: &Dictionary) -> bool {
    let Some(file) = resolve(doc, descriptor, b"FontFile3").and_then(|f| f.as_stream().ok()) else {
        return false;
    };
    if !is_name(&file.dict, b"Subtype", b"Type1C") {
        return false;
    }
    let data = file
        .decompressed_content()
        .unwrap_or_else(|_| file.content.clone());
    guarded(|| {
        let table = cff_parser::Table::parse(&data).expect("a CFF font");
        table.encoding.get_code_to_sid_table(&table.charset);
        Ok(())
    })
    .is_err()
}

/// The most page content, in bytes, that `join_pages` may copy. Only a file whose pages all
/// share the same large content should get near it.
const MAX_COPIED_CONTENT: usize = 256 << 20;

/// pdf-extract forgets its fonts after every page, and loading them again was most of the
/// running time (one book has 16 fonts and loaded them 19,595 times). It keeps them while
/// a page draws other content, so build pages that each draw many of the original ones.
///
/// Fonts are remembered by name, and a name can mean another font on another page. A new
/// group starts whenever that happens.
fn join_pages(doc: &mut Document) {
    let mut groups: Vec<Dictionary> = Vec::new();
    let mut known = HashMap::new();
    let mut previous_mixed = false;
    let mut copied = 0;
    for page in doc.get_pages().into_values() {
        let resources = page_resources(doc, page);
        let mut fonts = HashMap::new();
        let mixed = collect_fonts(doc, &resources, &mut fonts, &mut HashSet::new(), 0);
        let clash = fonts
            .iter()
            .any(|(name, font)| known.get(name).is_some_and(|k| k != font));
        if groups.is_empty() || clash || mixed || previous_mixed {
            groups.push(Dictionary::new());
            known.clear();
        }
        known.extend(fonts);
        previous_mixed = mixed;

        let mut content = match doc.get_page_contents(page)[..] {
            // Usually one stream, which can stay compressed
            [id] => doc.get_object(id).and_then(Object::as_stream).cloned(),
            _ => doc
                .get_page_content(page)
                .map(|data| Stream::new(Dictionary::new(), data)),
        }
        .unwrap_or_else(|_| Stream::new(Dictionary::new(), Vec::new()));
        copied += content.content.len();
        if copied > MAX_COPIED_CONTENT {
            return; // The pages still work as they are, only slower
        }
        content.dict.set("Resources", resources);
        let content = doc.add_object(content);
        if let Some(group) = groups.last_mut() {
            group.set(format!("P{}", group.len()), content);
        }
    }

    let space = dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    };
    let kids: Vec<Object> = groups
        .into_iter()
        .map(|group| {
            // Write a space after each page, so a page break always ends a word
            let draw_all: String = (0..group.len())
                .map(|i| format!("/P{i} Do BT /WfreqSpace 1 Tf ( ) Tj ET\n"))
                .collect();
            let content = doc.add_object(Stream::new(Dictionary::new(), draw_all.into_bytes()));
            doc.add_object(dictionary! {
                "Type" => "Page",
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! {
                    "XObject" => group,
                    "Font" => dictionary! { "WfreqSpace" => space.clone() },
                },
                "Contents" => content,
            })
            .into()
        })
        .collect();
    let pages = doc.add_object(dictionary! {
        "Type" => "Pages", "Count" => kids.len() as i64, "Kids" => kids,
    });
    let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", root);
}

/// A page can leave out `Resources` and use the ones of a parent. Returns a reference, so
/// that pages with the same resources share them.
fn page_resources(doc: &mut Document, page: ObjectId) -> Object {
    let mut node = page;
    // The limit is for broken files where the parents form a loop
    for _ in 0..64 {
        let Ok(dict) = doc.get_dictionary(node) else {
            break;
        };
        match dict.get(b"Resources") {
            Ok(reference @ Object::Reference(_)) => return reference.clone(),
            Ok(resources) => {
                let resources = resources.clone();
                let id = doc.add_object(resources);
                if let Ok(dict) = doc.get_dictionary_mut(node) {
                    dict.set("Resources", id);
                }
                return id.into();
            }
            Err(_) => match dict.get(b"Parent").and_then(Object::as_reference) {
                Ok(parent) => node = parent,
                Err(_) => break,
            },
        }
    }
    Dictionary::new().into()
}

/// Adds every font that `resources` and the forms inside it name to `fonts`.
/// Returns true if one name stands for two different fonts.
fn collect_fonts(
    doc: &Document,
    resources: &Object,
    fonts: &mut HashMap<Vec<u8>, Object>,
    seen: &mut HashSet<ObjectId>,
    depth: usize,
) -> bool {
    let Ok(resources) = deref(doc, resources).as_dict() else {
        return false;
    };
    let entries = |key| resolve(doc, resources, key).and_then(|d| d.as_dict().ok());
    let mut mixed = false;
    for (name, font) in entries(b"Font").into_iter().flatten() {
        let old = fonts.insert(name.clone(), font.clone());
        mixed |= old.is_some_and(|old| old != *font);
    }
    for (_, form) in entries(b"XObject").into_iter().flatten() {
        // Forms can share or contain each other, so look at each one only once
        let Ok(id) = form.as_reference() else {
            continue;
        };
        if !seen.insert(id) {
            continue;
        }
        let form = deref(doc, form).as_stream();
        if let Ok(resources) = form.and_then(|f| f.dict.get(b"Resources")) {
            // Too deep to follow: play safe and keep the page on its own
            mixed |= depth > 8 || collect_fonts(doc, resources, fonts, seen, depth + 1);
        }
    }
    mixed
}

/// PDFs often store "fi" and similar pairs as one character, which would make "ﬁrst"
/// and "first" two different words.
fn expand_ligatures(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            'ﬀ' => out.push_str("ff"),
            'ﬁ' => out.push_str("fi"),
            'ﬂ' => out.push_str("fl"),
            'ﬃ' => out.push_str("ffi"),
            'ﬄ' => out.push_str("ffl"),
            'ﬅ' | 'ﬆ' => out.push_str("st"),
            _ => out.push(c),
        }
    }
    out
}

fn deref<'a>(doc: &'a Document, object: &'a Object) -> &'a Object {
    doc.dereference(object).map_or(object, |(_, o)| o)
}

fn resolve<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    dict.get(key).ok().map(|o| deref(doc, o))
}

fn is_number(object: &Object) -> bool {
    matches!(object, Object::Integer(_) | Object::Real(_))
}

fn is_name(dict: &Dictionary, key: &[u8], name: &[u8]) -> bool {
    dict.get(key)
        .and_then(Object::as_name)
        .is_ok_and(|n| n == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdf_extract::{Stream, dictionary};
    use std::path::PathBuf;

    fn stream(content: &[u8]) -> Object {
        Stream::new(Dictionary::new(), content.to_vec()).into()
    }

    /// A ToUnicode table that maps each (code, text) pair. `digits` is the code length in hex.
    fn to_unicode(digits: usize, pairs: &[(u32, &str)]) -> Object {
        let max = "F".repeat(digits);
        let min = "0".repeat(digits);
        let mut cmap = format!(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
             1 begincodespacerange\n<{min}> <{max}>\nendcodespacerange\n{} beginbfchar\n",
            pairs.len()
        );
        for (code, text) in pairs {
            let hex: String = text.encode_utf16().map(|u| format!("{u:04X}")).collect();
            cmap += &format!("<{code:0digits$X}> <{hex}>\n");
        }
        cmap += "endbfchar\nendcmap\nend\nend\n";
        stream(cmap.as_bytes())
    }

    /// Saves a PDF with one page per content stream and returns its path.
    /// `setup` adds objects and returns the fonts and XObjects the pages can use.
    fn pdf(
        name: &str,
        pages: &[&str],
        setup: impl FnOnce(&mut Document) -> (Dictionary, Dictionary),
    ) -> PathBuf {
        let mut doc = Document::with_version("1.5");
        let (mut fonts, xobjects) = setup(&mut doc);
        fonts.set(
            "Plain",
            dictionary! {
                "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
                "Encoding" => "WinAnsiEncoding",
            },
        );
        let tree = doc.new_object_id();
        let kids: Vec<Object> = pages
            .iter()
            .map(|content| {
                let content = doc.add_object(stream(content.as_bytes()));
                doc.add_object(dictionary! {
                    "Type" => "Page", "Parent" => tree, "Contents" => content,
                })
                .into()
            })
            .collect();
        doc.objects.insert(
            tree,
            dictionary! {
                "Type" => "Pages", "Count" => kids.len() as i64, "Kids" => kids,
                "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                "Resources" => dictionary! { "Font" => fonts, "XObject" => xobjects },
            }
            .into(),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
        doc.trailer.set("Root", catalog);
        let path = std::env::temp_dir().join(format!("wfreq-{name}-{}.pdf", std::process::id()));
        doc.save(&path).unwrap();
        path
    }

    fn words(path: &Path) -> Vec<String> {
        let text = parse(path).unwrap();
        std::fs::remove_file(path).unwrap();
        text.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn image_pixels_are_not_run_as_page_commands() {
        let path = pdf(
            "image",
            &[
                "BT /Plain 10 Tf 50 700 Td (before) Tj ET /Img Do BT /Plain 10 Tf 50 600 Td (after) Tj ET",
            ],
            |doc| {
                // These bytes parse as the "CS" operator without its operand
                let image = doc.add_object(Stream::new(
                    dictionary! { "Type" => "XObject", "Subtype" => "Image" },
                    b"CS\xffCS\xffCS\xff".to_vec(),
                ));
                (Dictionary::new(), dictionary! { "Img" => image })
            },
        );
        assert_eq!(words(&path), ["before", "after"]);
    }

    #[test]
    fn letters_with_range_widths_stay_in_one_word() {
        // Each letter is placed on its own, 5 units apart, in a font where all are 500 wide
        let path = pdf(
            "ranges",
            &[
                "BT /Mono 10 Tf 50 700 Td <0001> Tj 5 0 Td <0002> Tj 5 0 Td <0003> Tj 15 0 Td <0001> Tj ET",
            ],
            |doc| {
                let map = doc.add_object(to_unicode(4, &[(1, "c"), (2, "a"), (3, "t")]));
                let cid = doc.add_object(dictionary! {
                    "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "Mono", "DW" => 0,
                    "FontDescriptor" => dictionary! { "Type" => "FontDescriptor" },
                    "W" => vec![1.into(), 3.into(), 500.into()],
                });
                let font = dictionary! {
                    "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "Mono",
                    "Encoding" => "Identity-H", "ToUnicode" => map,
                    "DescendantFonts" => vec![cid.into()],
                };
                (dictionary! { "Mono" => font }, Dictionary::new())
            },
        );
        assert_eq!(words(&path), ["cat", "c"]);
    }

    #[test]
    fn huge_width_ranges_are_not_written_out() {
        let ranges: Vec<Object> = (0..1000)
            .flat_map(|_| [0.into(), 0xffff.into(), 500.into()])
            .collect();
        let mut doc = Document::with_version("1.5");
        let font = doc.add_object(dictionary! { "Subtype" => "CIDFontType2", "W" => ranges });
        repair(&mut doc);
        let widths = doc.get_dictionary(font).unwrap().get(b"W").unwrap();
        let total: usize = widths
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o.as_array().ok())
            .map(Vec::len)
            .sum();
        assert!(total <= MAX_EXPANDED_WIDTHS);
    }

    #[test]
    fn deeply_nested_forms_do_not_overflow_the_stack() {
        let path = pdf("nested", &["BT /Plain 10 Tf 50 700 Td (ok) Tj ET"], |doc| {
            let mut form = doc.add_object(stream(b""));
            for _ in 0..20_000 {
                let resources = dictionary! { "XObject" => dictionary! { "Next" => form } };
                let next = dictionary! { "Subtype" => "Form", "Resources" => resources };
                form = doc.add_object(Stream::new(next, Vec::new()));
            }
            (Dictionary::new(), dictionary! { "Next" => form })
        });
        assert_eq!(words(&path), ["ok"]);
    }

    #[test]
    fn type3_character_without_a_width_is_read() {
        let path = pdf(
            "type3",
            &["BT /T3 10 Tf 50 700 Td (\\000AB) Tj ET"],
            |doc| {
                let map = doc.add_object(to_unicode(2, &[(0, "x"), (65, "y"), (66, "z")]));
                let font = dictionary! {
                    "Type" => "Font", "Subtype" => "Type3", "ToUnicode" => map,
                    "FontMatrix" => vec![0.001.into(), 0.into(), 0.into(), 0.001.into(), 0.into(), 0.into()],
                    "Encoding" => dictionary! { "Differences" => Vec::<Object>::new() },
                    "FirstChar" => 65, "LastChar" => 66, "Widths" => vec![500.into(), 500.into()],
                };
                (dictionary! { "T3" => font }, Dictionary::new())
            },
        );
        assert_eq!(words(&path), ["xyz"]);
    }

    fn type1(descriptor: Dictionary, map: ObjectId) -> Dictionary {
        dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Embedded",
            "ToUnicode" => map, "FontDescriptor" => descriptor,
            "FirstChar" => 65, "LastChar" => 66, "Widths" => vec![500.into(), 500.into()],
        }
    }

    #[test]
    fn type1_font_without_an_encoding_is_read() {
        // B is not in the ToUnicode table and the font has no Encoding to fall back on
        let path = pdf("noenc", &["BT /F 10 Tf 50 700 Td (AB) Tj ET"], |doc| {
            let map = doc.add_object(to_unicode(2, &[(65, "A")]));
            let font = type1(dictionary! { "Type" => "FontDescriptor" }, map);
            (dictionary! { "F" => font }, Dictionary::new())
        });
        assert_eq!(words(&path), ["AB"]);
    }

    #[test]
    fn embedded_cff_font_with_more_codes_than_glyphs_is_read() {
        #[rustfmt::skip]
        let cff = vec![
            1, 0, 4, 1,                   // header
            0, 1, 1, 1, 2, b'F',          // name index: "F"
            0, 1, 1, 1, 13,               // top dict index, 12 bytes
            28, 0, 34, 15,                //   charset at 34
            28, 0, 31, 16,                //   Encoding at 31
            28, 0, 36, 17,                //   CharStrings at 36
            0, 0,                         // string index: empty
            0, 0,                         // global subr index: empty
            0, 1, 65,                     // encoding format 0: one code, 'A'
            0, 0,                         // charset format 0: no glyphs, then padding
            0, 1, 1, 1, 2, 14,            // CharStrings: only .notdef
        ];
        let path = pdf("cff", &["BT /F 10 Tf 50 700 Td (A) Tj ET"], |doc| {
            let map = doc.add_object(to_unicode(2, &[(65, "A")]));
            let file = doc.add_object(Stream::new(dictionary! { "Subtype" => "Type1C" }, cff));
            let font = type1(
                dictionary! { "Type" => "FontDescriptor", "FontFile3" => file },
                map,
            );
            (dictionary! { "F" => font }, Dictionary::new())
        });
        assert_eq!(words(&path), ["A"]);
    }

    #[test]
    fn a_page_that_cannot_be_read_does_not_lose_the_others() {
        // The second page asks for a colour space that does not exist
        let page = |word: &str| format!("BT /Plain 10 Tf 50 700 Td ({word}) Tj ET");
        let pages = [&page("one"), "/Missing cs", &page("three")];
        let path = pdf("badpage", &pages, |_| {
            (Dictionary::new(), Dictionary::new())
        });
        assert_eq!(words(&path), ["one", "three"]);
    }

    #[test]
    fn a_pdf_with_no_readable_page_is_an_error() {
        let path = pdf("allbad", &["/Missing cs"], |_| {
            (Dictionary::new(), Dictionary::new())
        });
        let error = parse(&path).unwrap_err().to_string();
        std::fs::remove_file(&path).unwrap();
        assert!(error.starts_with("cannot parse"), "{error}");
    }

    #[test]
    fn a_font_name_can_mean_another_font_on_the_next_page() {
        let show = "BT /F 10 Tf 50 700 Td (A) Tj ET";
        let path = pdf("fontnames", &[show, show, show], |doc| {
            let map = doc.add_object(to_unicode(2, &[(65, "same")]));
            let font = type1(dictionary! { "Type" => "FontDescriptor" }, map);
            (dictionary! { "F" => font }, Dictionary::new())
        });
        // Give the second page its own font under the same name
        let mut doc = Document::load(&path).unwrap();
        let map = doc.add_object(to_unicode(2, &[(65, "other")]));
        let font = type1(dictionary! { "Type" => "FontDescriptor" }, map);
        let page = doc.get_pages()[&2];
        let resources = dictionary! { "Font" => dictionary! { "F" => font } };
        let page = doc.get_dictionary_mut(page).unwrap();
        page.set("Resources", resources);
        doc.save(&path).unwrap();
        assert_eq!(words(&path), ["same", "other", "same"]);
    }

    #[test]
    fn ligatures_become_plain_letters() {
        let path = pdf("ligature", &["BT /F 10 Tf 50 700 Td (AB) Tj ET"], |doc| {
            let map = doc.add_object(to_unicode(2, &[(65, "\u{fb01}"), (66, "t")]));
            let font = type1(dictionary! { "Type" => "FontDescriptor" }, map);
            (dictionary! { "F" => font }, Dictionary::new())
        });
        assert_eq!(words(&path), ["fit"]);
    }
}
