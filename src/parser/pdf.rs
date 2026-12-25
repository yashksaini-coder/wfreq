//! Reads PDF files with the `pdf-extract` crate.
//!
//! `pdf-extract` panics on, or misreads, some valid PDFs.
//! [`guarded`] turns those panics into errors.

use crate::error::CliError;
use pdf_extract::{Document, OutputError, PlainTextOutput, output_doc, output_doc_page};
use std::cell::Cell;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::Once;

pub fn parse(file_path: &Path) -> Result<String, CliError> {
    let parse_error = |reason| CliError::Parse {
        path: file_path.to_path_buf(),
        reason,
    };

    let doc = guarded(|| {
        let mut doc = Document::load(file_path)?;
        // Many PDFs are encrypted with an empty password, only to restrict printing or editing
        if doc.is_encrypted() {
            doc.decrypt("")?;
        }
        Ok(doc)
    })
    .map_err(parse_error)?;

    let mut text = String::new();
    if guarded(|| output_doc(&doc, &mut PlainTextOutput::new(&mut text))).is_err() {
        // Something on one page failed: go page by page to keep the text of the others.
        // ponytail: each call lists all the pages again, so this is quadratic in the page
        // count. Fine for a fallback; build a one-page document per call if it gets slow.
        text.clear();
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
    Ok(text)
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

#[cfg(test)]
mod tests {
    use super::*;
    use pdf_extract::{Dictionary, Object, Stream, dictionary};
    use std::path::PathBuf;

    fn stream(content: &[u8]) -> Object {
        Stream::new(Dictionary::new(), content.to_vec()).into()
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
}
