use std::path::Path;

use anyhow::{Context, Result};
use u_forge_core::queue::CancellationToken;
use u_forge_documents::{CancelToken, Edition, Format, Header, Library, Location, UNGROUPED};

fn import(library: &mut Library, name: &str, bytes: &[u8]) -> Result<Edition> {
    let token = CancelToken::new();
    let format = Format::from_path(Path::new(name)).unwrap();
    let source = library.stage_with_cancellation(None, UNGROUPED, name, format, bytes, &token)?;
    let edition = || {
        library
            .editions()?
            .into_iter()
            .find(|e| e.source == source)
            .context("edition")
    };
    let mut pdf = None;
    let result = edition()?.convert(bytes.to_vec(), &mut pdf, &token, None)?;
    assert!(pdf.is_none());
    assert!(result.is_complete(), "{name}: {result:?}");
    assert!(library.publish(&result, &token)?.is_complete());
    library
        .editions()?
        .into_iter()
        .find(|e| e.source == source)
        .context("published edition")
}

#[test]
fn csv_headers_find_the_record_and_its_markdown_row() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let edition = import(
        &mut library,
        "Tolls.csv",
        b"Boat,Day,Night\nSkiff,One brass,Two brass\nBarge,One silver,Closed\n",
    )?;
    let words = library.words("Barge Night", None, 5, &CancellationToken::new())?;
    assert_eq!(words.hits.len(), 1);
    let hit = &words.hits[0].passage;
    assert_eq!(hit.location, Some(Location::Record(3)));
    let row = hit.table.as_ref().unwrap();
    assert_eq!(
        row.header,
        Header::Columns(vec!["Boat".into(), "Day".into(), "Night".into()])
    );
    assert_eq!(row.cells[2], "Closed");
    let reading = library.read_markdown(&edition, Some(hit))?.unwrap();
    assert!(reading.text[reading.location.unwrap()].contains("Closed"));
    Ok(())
}
