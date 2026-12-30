use std::sync::Arc;

use super::*;
use crate::{Library, Retrieval, tests::common::Model};
use docling_core::Node;
use u_forge_core::{queue::CancellationToken, text::count_tokens};

fn page(doc: &mut DoclingDocument, page_no: usize) {
    doc.push(Node::PageInfo {
        page_no,
        width: 600.,
        height: 800.,
    });
}

fn paragraph(doc: &mut DoclingDocument, text: &str) {
    doc.push(Node::Located {
        location: [20, 20, 440, 90],
        inner: Box::new(Node::Paragraph { text: text.into() }),
    });
}

fn passages(doc: &DoclingDocument) -> Vec<Passage> {
    let mut issues = Vec::new();
    let source = Source::new(uuid::Uuid::nil(), b"Crossing the Blackwater");
    let (passages, _) = extract(doc, &source, &mut issues, &CancelToken::new()).unwrap();
    assert!(issues.is_empty(), "{issues:?}");
    assert!(passages.iter().all(|p| p.source == source));
    passages
}

#[test]
fn retains_preamble_and_headingless_prose() {
    let mut doc = DoclingDocument::new("Ferry");
    page(&mut doc, 1);
    paragraph(&mut doc, "The ferryman takes no copper.");
    paragraph(&mut doc, "He will trade passage for a song.");
    let intro = passages(&doc);
    assert_eq!(intro.len(), 1);
    assert!(intro[0].headings.is_empty());
    assert_eq!(intro[0].text, doc.export_to_markdown().trim());
    doc.add_heading(1, "The crossing");
    doc.add_heading(2, "Empty boats");
    doc.add_heading(2, "Singing");
    paragraph(&mut doc, "Sing a ballad he has not heard before.");
    let found = passages(&doc);
    assert_eq!(found.len(), 2);
    assert_eq!(found[0], intro[0]);
    assert_eq!(found[1].headings, ["The crossing", "Singing"]);
}

#[test]
fn adjacent_paragraphs_share_pages_but_not_the_next_heading() {
    let mut doc = DoclingDocument::new("Ferry");
    page(&mut doc, 1);
    doc.add_heading(1, "Crossings");
    doc.add_heading(3, "Night fares");
    paragraph(&mut doc, "Pay three silver after sunset.");
    page(&mut doc, 2);
    paragraph(&mut doc, "A lit shrine lantern waives the fare.");
    doc.add_heading(2, "Flood warning");
    paragraph(&mut doc, "Take the ridge trail when the red flag flies.");
    doc.add_heading(2, "Flood warning");
    paragraph(&mut doc, "Return to the dock when the flag falls.");
    assert_eq!(
        markdown::export(&doc, &CancelToken::new()).unwrap().text,
        doc.export_to_markdown()
    );
    let found = passages(&doc);
    assert_eq!(found.len(), 3);
    assert_eq!(found[0].headings, ["Crossings", "Night fares"]);
    assert_eq!(
        found[0].text,
        "Pay three silver after sunset.\n\nA lit shrine lantern waives the fare."
    );
    assert_eq!(found[0].item_ref, "#/texts/2");
    assert_eq!(
        found[0]
            .regions
            .iter()
            .map(|r| r.page_no)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(found[1].headings, ["Crossings", "Flood warning"]);
    assert_eq!(found[1].regions.len(), 1);
    assert_eq!(found[1].regions[0].page_no, 2);
    assert_ne!(found[1].item_ref, found[2].item_ref);
}

#[tokio::test]
async fn oversized_item_splits_with_unique_locations_and_heading_budget() -> anyhow::Result<()> {
    check_split(&"é銀".repeat(1200)).await
}

#[tokio::test]
async fn escaped_prose_cites_only_the_contributing_pages() -> anyhow::Result<()> {
    check_split(&format!("D&amp;D\\_&lt;銀&gt;{}", "é銀".repeat(1200))).await
}

async fn check_split(page_text: &str) -> anyhow::Result<()> {
    let mut doc = DoclingDocument::new("Ferry");
    page(&mut doc, 1);
    doc.add_heading(1, "Crossings");
    doc.add_heading(2, "Fares");
    let page_len = docling_core::text_char_len(page_text);
    let long = page_text.repeat(2);
    paragraph(&mut doc, &long);
    doc.push(Node::ProvContinuation {
        location: [10, 5, 420, 60],
        prev_end: page_len,
        span: [page_len, 2 * page_len],
        page_skip: 1,
        exact: None,
    });
    page(&mut doc, 2);
    doc.add_heading(1, "The ridge");
    paragraph(&mut doc, "Camp above the trail.");
    let boxes = Vec::<Region>::deserialize(&doc.export_to_json_value()["texts"][2]["prov"])?;
    assert_ne!(boxes[0].bbox, boxes[1].bbox);
    let root = tempfile::tempdir()?;
    let (mut found, inputs, conversion) = index_and_reopen(doc, root.path()).await?;
    assert_eq!(inputs.last().unwrap(), "The ridge\nCamp above the trail.");
    assert_eq!(found.pop().unwrap().headings, ["The ridge"]);
    assert!(found.len() > 1);
    assert_eq!(
        found
            .iter()
            .map(|p| &p.item_ref)
            .collect::<HashSet<_>>()
            .len(),
        found.len()
    );
    assert_eq!(
        found.iter().map(|p| p.text.as_str()).collect::<String>(),
        long
    );
    assert_eq!(found[0].regions.len(), 1);
    assert_eq!(found[0].regions[0].page_no, 1);
    let tail = found.last().unwrap();
    assert_eq!(tail.regions.len(), 1);
    assert_eq!(tail.regions[0].page_no, 2);
    assert_eq!(tail.regions[0].charspan[1], 2 * page_len);
    let mut offset = 0;
    for (p, input) in found.iter().zip(inputs.iter()) {
        assert_eq!(
            &conversion.text[conversion.ranges[&p.locator()].clone()],
            p.text
        );
        assert_eq!(p.headings, ["Crossings", "Fares"]);
        assert_eq!(input, &format!("Crossings Fares\n{}", p.text));
        assert!(count_tokens(input) <= u_forge_core::MAX_CHUNK_TOKENS);
        let end = offset + docling_core::text_char_len(&p.text);
        let expected = boxes
            .iter()
            .filter(|r| offset < r.charspan[1] && end > r.charspan[0])
            .map(|r| Region {
                charspan: [offset.max(r.charspan[0]), end.min(r.charspan[1])],
                ..r.clone()
            })
            .collect::<Vec<_>>();
        assert_eq!(p.regions, expected);
        offset = end;
    }
    Ok(())
}

#[tokio::test]
async fn decorative_picture_keeps_the_rule_and_exception_together() -> anyhow::Result<()> {
    let mut doc = DoclingDocument::new("Ferry");
    page(&mut doc, 1);
    doc.add_heading(2, "Night fares");
    let picture = |caption: Option<&str>| Node::Picture {
        caption: caption.map(str::to_owned),
        caption_href: None,
        image: None,
        classification: None,
        description: None,
        caption_parent: docling_core::CaptionParent::Item,
        caption_location: caption.map(|_| [20, 200, 440, 240]),
    };
    paragraph(&mut doc, "Pay three silver after sunset.");
    doc.push(picture(None));
    paragraph(&mut doc, "A lit shrine lantern waives the fare.");
    doc.push(picture(Some("The ferryman's seal")));
    doc.push(Node::Located {
        location: [20, 300, 440, 340],
        inner: Box::new(Node::LabeledText {
            label: "footnote".into(),
            text: "A counterfeit seal turns blue in moonlight.".into(),
            href: None,
            level: None,
        }),
    });

    assert_eq!(
        markdown::export(&doc, &CancelToken::new())?.text,
        doc.export_to_markdown()
    );
    let root = tempfile::tempdir()?;
    let (found, inputs, conversion) = index_and_reopen(doc, root.path()).await?;
    let source = |i: usize| &conversion.text[conversion.ranges[&found[i].locator()].clone()];
    assert!(source(0).starts_with("Pay three silver"));
    assert!(source(0).ends_with("waives the fare."));
    assert!(source(1).contains("The ferryman's seal"));
    assert_eq!(source(2), found[2].text);
    let words = Library::open_in(root.path())?.words(
        "silver lantern",
        None,
        3,
        &CancellationToken::new(),
    )?;
    assert_eq!(words.hits.len(), 1);
    assert_eq!(words.hits[0].passage, found[0]);
    assert_eq!(found[0].regions.len(), 2);
    assert_eq!(
        inputs,
        [
            "Night fares\nPay three silver after sunset.\n\nA lit shrine lantern waives the fare.",
            "Night fares\nThe ferryman's seal",
            "Night fares\nA counterfeit seal turns blue in moonlight.",
        ]
    );
    Ok(())
}

async fn index_and_reopen(
    doc: DoclingDocument,
    root: &std::path::Path,
) -> anyhow::Result<(Vec<Passage>, Vec<String>, Conversion)> {
    let mut library = Library::open_in(root)?;
    let source = library.stage("Ferry", b"Crossing the Blackwater")?;
    let import = crate::project(
        source.clone(),
        docling_pdf::Converted {
            document: doc,
            completion: docling_pdf::Completion::Complete,
        },
        &CancelToken::new(),
    )?;
    assert!(library.publish(&import, &CancelToken::new())?.is_complete());
    let cancel = CancellationToken::new();
    let model = Arc::new(Model::default());
    let count = Retrieval::from(library)
        .index(&source, &model.queue(), &cancel)
        .await?;
    let library = Library::open_in(root)?;
    let found = import.passages;
    assert_eq!(count, found.len());
    let inputs = model.inputs.lock().unwrap().clone();
    assert_eq!(inputs.len(), count);
    for p in &found {
        assert_eq!(library.resolve(p)?.as_ref(), Some(p));
    }
    Ok((found, inputs, import.conversion.unwrap()))
}
