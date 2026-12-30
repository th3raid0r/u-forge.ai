use std::path::Path;

use anyhow::{Context, Result};
use u_forge_core::queue::CancellationToken;
use u_forge_documents::{CancelToken, Edition, Format, Header, Library, Location, UNGROUPED};

pub(super) fn import(library: &mut Library, name: &str) -> Result<Edition> {
    let bytes = fixture(name);
    let token = CancelToken::new();
    let format = Format::from_path(Path::new(name)).unwrap();
    let source = library.stage_with_cancellation(None, UNGROUPED, name, format, &bytes, &token)?;
    let edition = || {
        library
            .editions()?
            .into_iter()
            .find(|e| e.source == source)
            .context("edition")
    };
    let mut pdf = None;
    let result = edition()?.convert(bytes, &mut pdf, &token, None)?;
    assert!(pdf.is_none());
    assert!(result.is_complete(), "{name}: {result:?}");
    assert!(library.publish(&result, &token)?.is_complete());
    library
        .editions()?
        .into_iter()
        .find(|e| e.source == source)
        .context("published edition")
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../benchmarks/documents")
            .join(name),
    )
    .unwrap()
}

#[test]
fn prose_search_reopens_the_exact_markdown_for_every_format() -> Result<()> {
    let profile = tempfile::tempdir()?;
    for (name, query, phrase) in [
        ("Signal.md", "violet", "watch has been bribed"),
        ("Password.txt", "kingfisher", "opens the wicket"),
        ("Warrant.docx", "amnesty", "name the fence"),
        ("Oath.odt", "witness", "drowned court"),
        ("Curse.rtf", "brine", "surrender a memory"),
        ("Ferry.html", "pearls", "in lieu of silver"),
    ] {
        let edition = import(&mut Library::open_in(profile.path())?, name)?;
        let library = Library::open_in(profile.path())?;
        let result = library.words(query, None, 5, &CancellationToken::new())?;
        assert_eq!(result.hits.len(), 1, "{name}");
        let hit = &result.hits[0].passage;
        assert_eq!(hit.source, edition.source);
        assert_eq!(library.original(&edition.source)?.unwrap(), fixture(name));
        assert!(
            hit.regions.is_empty() && hit.text.contains(phrase),
            "{name}: {hit:?}"
        );
        if name == "Password.txt" {
            assert!(hit.headings.is_empty() && hit.text.contains("# Three knocks"));
        } else if name == "Signal.md" {
            assert_eq!(hit.headings, ["The lighthouse", "Smugglers’ code"]);
            for (query, expected) in [
                ("bridge", "- Two flashes: hide the cargo under the bridge."),
                (
                    "dockmaster",
                    "- One flash: unload at the wharf.  \nLeave a crate for the dockmaster.",
                ),
            ] {
                let choices = library.words(query, None, 5, &CancellationToken::new())?;
                assert_eq!(choices.hits.len(), 1);
                let choice = &choices.hits[0].passage;
                assert_eq!(choice.text, expected);
                let reading = library.read_markdown(&edition, Some(choice))?.unwrap();
                assert_eq!(&reading.text[reading.location.unwrap()], expected);
            }
        }
        let reading = library.read_markdown(&edition, Some(hit))?.unwrap();
        let range = reading.location.unwrap();
        assert!(
            reading.text[range.clone()].contains(phrase),
            "{name}: {reading:?}",
            reading = reading.text
        );
        assert_eq!(hit.location, Some(Location::MarkdownBytes(range)));
    }
    Ok(())
}

#[test]
fn introductions_precede_the_first_heading_in_search_and_reader() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    for (name, query, introduction, heading) in [
        (
            "Ferry.html",
            "kingfisher",
            "The password is kingfisher.",
            "The ferry strike",
        ),
        (
            "Tides.epub",
            "pennant",
            "At low water, watch for the black pennant.",
            "Chapter One: Flood",
        ),
    ] {
        let edition = import(&mut library, name)?;
        let words = library.words(query, None, 5, &CancellationToken::new())?;
        assert_eq!(words.hits.len(), 1, "{name}");
        let hit = &words.hits[0].passage;
        assert!(hit.headings.is_empty());
        assert_eq!(hit.text, introduction);
        let reading = library.read_markdown(&edition, Some(hit))?.unwrap();
        let range = reading.location.unwrap();
        assert_eq!(&reading.text[range.clone()], introduction);
        assert!(reading.text[range.end..].contains(heading));
    }
    Ok(())
}

#[test]
fn epub_spine_and_chapter_disambiguate_the_same_signal() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let edition = import(&mut library, "Tides.epub")?;
    let mut last = 0;
    for (chapter, action) in [("Flood", "lifeboat"), ("Ebb", "tunnel")] {
        let words = library.words(
            &format!("{chapter} beacon"),
            None,
            5,
            &CancellationToken::new(),
        )?;
        assert_eq!(words.hits.len(), 1, "{words:?}");
        let hit = &words.hits[0].passage;
        assert!(hit.regions.is_empty());
        assert!(hit.headings.last().unwrap().ends_with(chapter));
        let reading = library.read_markdown(&edition, Some(hit))?.unwrap();
        let range = reading.location.unwrap();
        assert!(range.start > last);
        last = range.end;
        let marked = &reading.text[range];
        assert!(marked.contains(action) && marked.contains("Light the blue beacon."));
    }
    Ok(())
}

#[test]
fn labels_retrieve_the_right_record_and_absolute_sheet_coordinates() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    for (file, query, location, columns, cells) in [
        (
            "Tolls.csv",
            "Barge Night",
            Location::Record(3),
            ["Boat", "Day", "Night"],
            ["Barge", "One silver", "Closed"],
        ),
        (
            "Patrols.xlsx",
            "Estuary Dusk 2",
            Location::Sheet {
                name: "Estuary".into(),
                first_column: 3,
                row: 7,
            },
            ["Roll", "Dawn", "Dusk"],
            ["2", "Raise the boom", "Release the decoy"],
        ),
    ] {
        let edition = import(&mut library, file)?;
        let words = library.words(query, None, 5, &CancellationToken::new())?;
        assert_eq!(words.hits.len(), 1, "{words:?}");
        let hit = &words.hits[0].passage;
        assert!(hit.regions.is_empty());
        assert_eq!(hit.location, Some(location));
        let row = hit.table.as_ref().unwrap();
        assert_eq!(
            row.header,
            Header::Columns(columns.map(String::from).to_vec())
        );
        assert_eq!(row.row, 2);
        assert_eq!(row.cells, cells);
        let reading = library.read_markdown(&edition, Some(hit))?.unwrap();
        let marked = &reading.text[reading.location.unwrap()];
        assert!(marked.contains(cells[1]) && marked.contains(cells[2]));
        assert!(!marked.contains(columns[2]));
    }
    Ok(())
}
