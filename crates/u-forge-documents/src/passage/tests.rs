use super::*;
use docling_core::Node;
use u_forge_core::text::count_tokens;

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
    let passages = extract(doc, &source, &mut issues, &CancelToken::new()).unwrap();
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

#[test]
fn oversized_item_splits_with_unique_locations_and_heading_budget() {
    let mut doc = DoclingDocument::new("Ferry");
    page(&mut doc, 1);
    doc.add_heading(1, "Crossings");
    doc.add_heading(2, "Fares");
    let long = "é銀".repeat(2400);
    paragraph(&mut doc, &long);
    doc.add_heading(1, "The ridge");
    paragraph(&mut doc, "Camp above the trail.");
    let mut found = passages(&doc);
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
    for p in &found {
        assert_eq!(p.headings, ["Crossings", "Fares"]);
        assert!(
            count_tokens(&format!("Crossings Fares\n{}", p.text)) <= u_forge_core::MAX_CHUNK_TOKENS
        );
        assert_eq!(p.regions.len(), 1);
    }
}
