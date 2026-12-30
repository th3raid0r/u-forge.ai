use super::*;
use docling_core::{DoclingDocument, Node, Table};
use docling_pdf::Converted;

#[path = "../tests/common/mod.rs"]
pub(super) mod common;

fn project_pages(doc: DoclingDocument, completion: Completion) -> Import {
    project(
        Source {
            document_id: Uuid::from_u128(1),
            revision: "test".into(),
        },
        Converted {
            document: doc,
            completion,
        },
        &CancelToken::new(),
    )
    .unwrap()
}

fn page(doc: &mut DoclingDocument, page_no: usize) {
    doc.nodes_mut().push(Node::PageInfo {
        page_no,
        width: 600.,
        height: 1000.,
    });
}

pub(super) fn harbor(repeat: bool) -> DoclingDocument {
    let mut doc = DoclingDocument::new("Harbor");
    for p in 1..=2 {
        page(&mut doc, p);
        doc.add_heading(1, "Dockside");
        doc.nodes_mut().push(Node::Located {
            location: [10, 20, 120, 40],
            inner: Box::new(Node::Paragraph {
                text: "A ship arrives.".into(),
            }),
        });
        let mut rows = Vec::new();
        if p == 1 || repeat {
            rows.push(vec!["Roll d100".into(), "Harbor consequence".into()]);
        }
        rows.push(if p == 1 {
            vec!["1".into(), "Wait".into()]
        } else {
            vec!["73".into(), "Open the floodgate".into()]
        });
        doc.nodes_mut().push(Node::Located {
            location: [30, 50, 300, 400],
            inner: Box::new(Node::Table(Table {
                rows,
                ..Default::default()
            })),
        });
    }
    doc
}

#[test]
fn cites_local_grid_and_keeps_headerless_row_zero() {
    for repeat in [true, false] {
        let doc = harbor(repeat);
        let markdown = doc.export_to_markdown();
        let import = project_pages(doc, Completion::Complete);
        assert_eq!(import.conversion.as_ref().unwrap().text, markdown);
        assert!(import.is_complete(), "{import:#?}");
        assert_eq!(import.pages_done, 2);
        let passage = import
            .passages
            .iter()
            .find(|p| p.text == "73\tOpen the floodgate")
            .unwrap();
        assert_eq!(passage.source, import.source);
        assert_eq!(passage.item_ref, "#/tables/1");
        assert_eq!(passage.headings, ["Dockside"]);
        assert_eq!(passage.regions[0].page_no, 2);
        let table = passage.table.as_ref().unwrap();
        let conversion = import.conversion.as_ref().unwrap();
        let line = &markdown[conversion.ranges[&passage.locator()].clone()];
        assert!(
            line.contains("73") && line.contains("Open the floodgate") && !line.contains('\n'),
            "{line}"
        );
        assert_eq!(table.cells, ["73", "Open the floodgate"]);
        assert_eq!(table.row, usize::from(repeat));
        assert_eq!(
            table.header,
            if repeat {
                Header::RepeatedFirstRow(vec!["Roll d100".into(), "Harbor consequence".into()])
            } else {
                Header::Ambiguous
            }
        );
        assert!(
            import
                .passages
                .iter()
                .any(|p| p.text == "A ship arrives." && p.regions[0].page_no == 2)
        );
    }
}

#[test]
fn cites_the_full_paragraph_when_inline_spans_share_a_reference() {
    let mut doc = DoclingDocument::new("Gate");
    page(&mut doc, 1);
    doc.add_heading(1, "Watch orders");
    let rule = "Open the gate *only* at dusk.";
    for text in [rule, "Report to the captain."] {
        doc.nodes_mut().push(Node::Located {
            location: [10, 20, 120, 40],
            inner: Box::new(Node::Paragraph { text: text.into() }),
        });
    }
    let import = project_pages(doc, Completion::Complete);
    assert!(import.is_complete());
    assert_eq!(import.passages.len(), 1);
    let passage = &import.passages[0];
    assert_eq!(passage.text, format!("{rule}\n\nReport to the captain."));
    assert_eq!(passage.regions.len(), 2);
    assert_eq!(passage.item_ref, "#/texts/1");
    assert_eq!(passage.regions[0].page_no, 1);
    assert_eq!(passage.headings, ["Watch orders"]);
}

fn consequences(item: &str) -> DoclingDocument {
    use docling_pdf::{PdfPage, TextCell, assemble, layout::Region};

    let mut cells = Vec::new();
    let mut regions = Vec::new();
    for (label, text, t) in [
        ("list_item", "73. Open the floodgate", 20.),
        ("list_item", item, 50.),
        ("checkbox_selected", "Wounded", 80.),
        ("checkbox_unselected", "Wounded", 110.),
    ] {
        let (l, r, b) = (40., 240., t + 12.);
        cells.push(TextCell {
            text: text.into(),
            l,
            t,
            r,
            b,
        });
        regions.push(Region {
            label,
            score: 1.,
            l,
            t,
            r,
            b,
        });
    }
    let page = PdfPage::from_cells(600., 1000., 1., cells);
    let (mut nodes, _) = assemble::assemble_page(&page, regions, &[], &[], None);
    assemble::stamp_page_no(&mut nodes, 1);
    let mut doc = DoclingDocument::new("Consequences");
    doc.nodes_mut().extend(nodes);
    doc
}

#[test]
fn split_list_hit_marks_only_its_part_of_the_export() -> anyhow::Result<()> {
    let exception = "Exception: the ferryman carries healers across for free.";
    let item = format!(
        "(74) Wait *only* until dusk. {}{exception}",
        "The eastern pier charges one copper per passenger. ".repeat(240)
    );
    let document = consequences(&item);
    let markdown = document.export_to_markdown();
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let source = library.stage("Consequences", b"Ferry rules")?;
    let cancel = CancelToken::new();
    let import = project(
        source,
        Converted {
            document,
            completion: Completion::Complete,
        },
        &cancel,
    )?;
    library.publish(&import, &cancel)?;
    drop(library);

    let library = Library::open_in(profile.path())?;
    let found = library.words(
        "healers",
        None,
        1,
        &u_forge_core::queue::CancellationToken::new(),
    )?;
    let hit = &found.hits[0].passage;
    assert!(hit.item_ref.starts_with("#/texts/1@"));
    let reading = library
        .read_markdown(&found.editions[0], Some(hit))?
        .unwrap();
    assert_eq!(reading.text, markdown);
    let marked = &reading.text[reading.location.unwrap()];
    assert!(marked.contains(exception));
    assert!(!marked.contains("until dusk"));
    assert_eq!(marked, hit.text);
    Ok(())
}

#[test]
fn cites_list_markers_and_distinguishes_identical_checkbox_labels() {
    let doc = consequences("(74) Wait *only* until dusk.");
    let import = project_pages(doc, Completion::Complete);
    assert!(import.is_complete(), "{import:#?}");
    let texts: Vec<_> = import.passages.iter().map(|p| p.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "73. Open the floodgate",
            "(74) Wait *only* until dusk.",
            "- [x] Wounded",
            "- [ ] Wounded",
        ]
    );
    for (index, passage) in import.passages.iter().enumerate() {
        let conversion = import.conversion.as_ref().unwrap();
        let location = conversion.ranges[&passage.locator()].clone();
        let line = &conversion.text[location];
        assert!(
            line.contains(["floodgate", "dusk", "[x]", "[ ]"][index]),
            "{line}"
        );
        assert_eq!(passage.item_ref, format!("#/texts/{index}"));
        assert_eq!(passage.regions[0].page_no, 1);
    }
}

#[test]
fn timed_out_documents_keep_only_completed_evidence_and_never_report_complete() {
    for done in [0, 1] {
        let mut doc = DoclingDocument::new("Interrupted");
        if done == 1 {
            page(&mut doc, 1);
            doc.nodes_mut().push(Node::Located {
                location: [10, 20, 120, 40],
                inner: Box::new(Node::Paragraph {
                    text: "First page only".into(),
                }),
            });
        }
        let import = project_pages(
            doc,
            Completion::TimedOut {
                pages_done: done,
                pages_selected: 2,
                budget: Duration::from_millis(100),
            },
        );
        assert!(!import.is_complete());
        assert_eq!(import.issues, [Issue::TimedOut]);
        assert_eq!((import.pages_done, import.pages_selected), (done, 2));
        assert_eq!(import.passages.len(), done);
    }
}

#[test]
fn distinguishes_uncitable_text_and_pages_without_passages() {
    let mut doc = harbor(true);
    page(&mut doc, 3);
    doc.add_paragraph("No location");
    let import = project_pages(doc, Completion::Complete);
    assert!(!import.is_complete());
    assert!(import.issues.contains(&Issue::NoPassagesOnPage(3)));
    assert!(
        import
            .issues
            .iter()
            .any(|i| matches!(i, Issue::MissingProvenance(_)))
    );
    assert!(!import.passages.iter().any(|p| p.text == "No location"));
}

#[test]
fn stop_before_loading_assets_and_distinguish_a_bad_pdf() {
    let mut importer = PdfImporter::new().unwrap();
    let token = CancelToken::new();
    token.cancel();
    assert!(matches!(
        importer.import(Uuid::nil(), b"", &token, None, None),
        Err(ImportError::Cancelled)
    ));
    assert!(matches!(
        importer.import(Uuid::nil(), b"", &CancelToken::new(), None, None),
        Err(ImportError::Conversion(_))
    ));
}
