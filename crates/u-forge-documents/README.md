# Import and find document passages

`Library::open(&UserPaths)` uses the user's `data_dir/documents/library.db`,
not a universe directory. This SQLite file holds source bytes, editions, passage
evidence, the Words index and optional passage vectors. It needs neither a model nor a server to reopen,
search or resolve a citation. `Library::open_in` takes an explicit **profile
data root** for tests or tools. Keep the library and `PdfImporter` on a
blocking worker; conversion runs outside the database transaction.

## Choose books for a universe

Open **File → Document Library**. The library shows all books, grouped
by the headings with checkboxes. Check the groups to search in this
universe. **All subscribed books** means all books in those groups, including for
Meaning's Words fallback. The Assistant and saved programs use the same
selection. Clear all checkboxes to search no books. These choices are
saved separately for each universe.

Use **New group…** or **Rename…**, enter the name and choose **Save group**.
Choose a group when importing a document, or use **Move…** on a book to change
its group for every universe. Moving keeps the current and pending editions
together without converting or indexing them again. Duplicate imports,
retries and replacements keep the existing group.

Existing books and new imports default to **Ungrouped**. Every universe
starts with only that group checked. Renaming it changes its label, not
its role as the default. For example, leave travel rules there and put a
smuggler’s ledger in **Salt Coast**. Check **Salt Coast** only in the harbor
campaign to keep its clues out of your other campaigns’ searches.

## Check a source on the desktop

Open **File → Document Library** and choose **Import document…**. Paste a path
or browse for a file, then click **Import document**. Choose PDF, EPUB, Markdown
(`.md`), plain text (`.txt`), DOCX, ODT, RTF, HTML, CSV or XLSX. Switch to
**Connections** while the book converts. Returning to the tab or choosing
**File → Document Library** again shows progress. The sidebar stays independent.

Try **Document Search** in the left panel with these samples:

- [Tides](../../benchmarks/documents/Tides.epub): search `Ebb beacon`. Both
  chapters give the same signal. Opening the hit highlights the tunnel
  instructions in Chapter Two, not the lifeboat in Chapter One.
- [Patrols](../../benchmarks/documents/Patrols.xlsx): search `Estuary Dusk 2`.
  The table starts at C5. Open C7:E7 and read E7 for dusk, not D7 for dawn.
- [Signal](../../benchmarks/documents/Signal.md): search `violet` for the code
  under **The lighthouse → Smugglers’ code**.

Only PDF conversion uses the bundled [Docling layout model](#exercise-the-converter-and-library),
not a Lemonade model. If the model is missing, reinstall or repair the app,
then use **Retry** on the saved copy. Retry also works after a failed or
cancelled conversion. Closing the library tab during import requests
cancellation too. A running page or conversion step may finish first.

Import [Salt](../../benchmarks/documents/Salt.pdf) and [Iron](../../benchmarks/documents/Iron.pdf).
Open **Document Search** in the left sidebar, not the graph search. Start in
**Words** with **All subscribed books**. Type `Roll d100 73` and press Enter.
Salt opens the floodgate; Iron seals the vault. Open the book menu above the
query and select Salt to narrow the results. Click its snippet to open the
indexed Markdown with the match highlighted. Choose **Show p. 2** in the reader
to see the stored PDF page, then **Back to passage** to resume reading.

In **Document Library**, choose **Replace…** on Salt, pick [Broken](../../benchmarks/documents/Broken.pdf)
and click **Replace document**. The old edition remains searchable until the new
one completes. Now search for just `73`: the continuation has no repeated
header. Grid rows are zero-based, not roll numbers.

To search by meaning, choose **Index for Meaning** on each current book.
This uses the active Standard and optional HQ models in Backend Settings.
Run it again after enabling HQ to fill missing coverage without reimporting.
Standard commits first, so cancelling HQ leaves Standard usable. Importing
alone doesn't request embeddings. **Words** stays available during indexing.

In **Document Search**, type a question and choose **Search Meaning**.
Try `release water?` for Salt or `protect riches!` for Iron.
Check the nearest passages and each edition's compatible indexed count, not
just its converted page count. Missing or incompatible indexes can leave a
book out of the results. If Meaning can't run, the sidebar explains why and
tries Words. **Search Words** runs the same text independently. Prefer
Words for exact rolls; semantic ranking can miss the relevant row. After
replacing or re-extracting a book, index its new passages again.

Choose **Search Best Match** to combine Words and Meaning. Check the stage
summary to see which lanes ran and whether the shortlist was reranked. The
sidebar, Assistant and scripts use the saved result count (initially 3).

To exercise these controls with temporary data and the staged build asset
from the repository root (deterministic embeddings, not a live model), run
`make build` first, then:

```sh
DOCLING_RS_PDF_WORKERS=1 DOCLING_LAYOUT_ONNX="$PWD/target/debug/.models/layout_heron_int8.onnx" \
  make test-backend-settings TEST_FILTER='desktop_pdf_ --ignored' V=1
```

## Import, retry and replace

1. Resolve `Format::from_path(path)` and call
   `library.stage_with_cancellation(None, group, title, format, &bytes, &cancel)`
   before conversion. Identical bytes recover their UUID and original format
   even under a new title. Same-title books with different bytes stay distinct.
   `editions()` lists
   current and pending sources. `coverage: None` means not yet published.
2. Find the matching edition and call `edition.convert(bytes, &mut pdf, &cancel, progress)`.
   Start with `let mut pdf = None` and reuse the lazy PDF importer. Other formats use
   Rust Docling with default features off and the stored format (no redetection).
   On restart, get the bytes from `library.original(&source)`.
   A conversion error or cancellation leaves previously published data alone.
3. `library.publish(&import, &cancel)` commits passages, coverage and Words
   together. A first partial import makes just the completed evidence
   searchable. A timeout with zero completed pages still records the issue.
   Retry with a fresh token; a complete edition is immutable on duplicate
   delivery. The return value describes the retained coverage.
4. Stage a replacement with `Some(document_id)` instead of `None`. The format
   can change. The short `stage` and `stage_replacement` methods assume PDF.
   Pending coverage is visible, but Words keeps using the current edition
   until a complete replacement commits. A later replacement supersedes the
   pending one; late publication cannot displace it. Explicitly choosing the
   current bytes again also supersedes a pending replacement. An ordinary
   duplicate import does not. Bytes already stored as history or under a
   different UUID return `AlreadyStored` with that source.

## How prose becomes a passage

New imports use Docling's Markdown export in reading order. A heading starts
a new section even when its title repeats. Text before the first heading or
in a book without headings stays searchable. A page turn alone doesn't end
a section. The importer splits prose within each section using core's ordinary
1,024-token chunk budget, allowing for the heading path repeated in Meaning
inputs. A heading on its own isn't a passage. List items and checkbox choices
stay separate. Table rows come from the original grid, not inferred Markdown
column names.

All three modes share these published passages. **Index for Meaning**
embeds the stored passages, not a new conversion. It doesn't regroup older
immutable imports.

## Read the indexed conversion

Choose **Read** on a book to open its full Docling Markdown in a read-only
workspace tab. The title and revision stay above the text. Opening a snippet
also shows the cited pages, heading, table location or text range. Scroll past
the highlight to compare nearby rules. **Document Search** keeps the query,
results and scroll position while you read or switch workspace tabs.
Opening another hit in that edition reuses its tab. Closing the reader never
edits the book.

The reader loads the Markdown produced during extraction, not a new conversion
or a reconstruction from quotes. If the library lacks that conversion (including
older imports), the reader says so. Search and the PDF page preview still work.

For a search integration, keep the `PassageEvidence` snapshot with the results.
Pass its matching `Edition` and `Passage` to the desktop's
`AppView::open_document`; for an unmarked book pass no passage.
`Library::read_markdown` checks both the revision and publication and returns
the corresponding UTF-8 byte range in the saved source. Map it through Kit's
`RenderedText::range_for_source`, not a search for the displayed quote.
Retiring a file revision preserves its Markdown and locations. There is one
snapshot per revision: an accepted retry of a partial import replaces the
snapshot and passages in the same transaction. Earlier hits keep their snippet
and page references but report the old conversion unavailable, even if an
identical quote survived the retry. The search owner retains its query, results
and scroll handle; selecting a reader tab does not submit another search.

## Read a citation

`library.words("Roll d100 73", Some(document_id), 10, &cancel)` uses core's
`queue::CancellationToken`; pass `None` for the whole library. Free-text
terms must all match the passage text, headings or column labels.
The returned hits are in native FTS5 order (lower score first). `truncated`
reports an additional match, not incomplete import coverage. Check `editions`
from the same snapshot, even on an empty result. Invalid input, missing scope,
query failure and cancellation are errors, not empty searches. No semantic
stage runs. A caller composing searches owns the query, scope and stage
outcomes separately from these source-specific hits.

Keep the matched `Passage` as the citation. `library.resolve(&passage)` checks
its entire evidence against the stored item and row, including retired
editions. `Ok(None)` means unavailable (for example, another profile or a
changed quote after partial retry); display the original citation, not a
similar title or a different revision. Use `source_page(&passage, page_no)`
for a cited page. It verifies the stored snapshot and calls Docling's
single-page renderer. Only inspection and conversion read the full PDF bytes.

## Retrieve evidence before answering

Use `Retrieval::for_world(library, graph.world_id()?)` for universe searches.
Each query reads current subscriptions and membership, not a cached book
list. An out-of-scope book UUID is treated like an unknown document.
Use `Retrieval::from(library)` for global operations. Both take a dedicated
library handle on Tokio. Call
`retrieval.index_for_meaning(&source, &standard, hq, &cancel).await` on a
current edition. Both queues embed the stored Words surfaces, including
published passages of partial imports. A retry or retirement invalidates
both lanes in the same transaction as Words publication. No library lock
is held during inference.

Call `retrieval.search_with(query, scope, request, &cancel).await` with a
document UUID or `None`. Build `PassageRequest` with the active queues,
`SearchCaller::User` for the desktop or `Unbound` for tools, and a request
from the run's `HybridSearchConfig`:

- `words` uses the same offline FTS query as `Library::words`.
- `meaning` sends the original query to compatible queues. Exact sqlite-vec
  cosine ranks passages in the same space, not merely the same vector width.
  HQ requires compatible Standard rows. If neither semantic lane can run,
  try Words. The low-level `PassageSearch::SemanticDuringGeneration` is
  for callers without a settled pause, not awaited Pi tools.
- `best_match` fuses passage ranks across lanes. The saved all-Meaning
  slider permits a Words retry on empty retrieval; explicit `alpha: 1`
  doesn't. Failed or incomplete reranking keeps the fused order.

Inspect `outcomes` before interpreting `hits`. Only an applied stage has a
window. `selected` describes the shortlist before reranking, distinct from
the individual candidate windows. Successful semantic evidence includes compatible vector counts for
each current edition in scope, including zero. Check these against `editions`
for missing books, partial conversions and pending replacements. A match in
another book isn't evidence for an unindexed one. Semantic ranks are nearest
neighbors, not a guarantee of relevance; use Words for exact roll numbers.
Retain each hit’s query UUID, one-based rank, original lane ranks, scores and
full `passage`. Cancel
through the parent queue token and await the operation; cancellation is an
error, not an empty result or a request to fall back.

## Exercise the converter and library

`make test-documents` runs model-free tests (including all nine non-PDF
fixtures) and Clippy. For real digital PDFs,
use the CPU [Docling layout model](https://github.com/docling-project/docling.rs/blob/v2.127.1/docs/MODELS.md).
The desktop build stages the pinned model beside the executable; the AppImage
ships it there too. The Rust build downloads ONNX Runtime via `ort-sys`;
PDFium, OCR, TableFormer, a tokenizer and a running server are not needed.
From the checkout root:

```sh
make test-document-pdfs
make build
DOCLING_LAYOUT_ONNX="$PWD/target/debug/.models/layout_heron_int8.onnx" \
  make inspect-pdf DOCUMENT_ID=67d7747f-eab0-47c6-8beb-52727d6eb1aa \
  PDF=benchmarks/documents/Salt.pdf | jq 'select(.table.cells[0] == "73")'
```

`test-document-pdfs` needs `jq` and an executable temporary directory. It
exercises real AppDir staging and Docling's lookup without a
`DOCLING_LAYOUT_ONNX` override. Separate developer tools can explicitly set
`DOCLING_LAYOUT_ONNX` to the staged model as above; adjust the path for a
custom `CARGO_TARGET_DIR` or release build.
It also checks scoped and combined Words after reopen: Salt and Iron disagree
on roll 73, Broken replaces Salt with an ambiguous continuation, and the
original Salt citation still resolves. A deterministic queue also checks
scoped and combined semantic retrieval and Words fallback on these real
extractions, not model quality. `inspect-pdf` only converts in memory.

### Compare real embeddings with Words on Linux

With `DOCLING_LAYOUT_ONNX` set to the staged layout path above and an already cached Standard EmbeddingGemma
GGUF Q8_0 and llama.cpp CPU backend:

- `make check-owned-document-pdfs` compiles and lists the exact comparison
  offline. This is not a live result.
- `make test-owned-document-pdfs` uses the owned `make test` runner and selects
  only that ignored test. It requires the assets and a completed comparison.
  Ordinary workspace and staged-only runs do not execute this live case.

The comparison first indexes [Ferry](../../benchmarks/documents/Ferry.pdf)
in its own temporary profile. It prints the recorded embedding inputs and
live top-three hits for the night fare, lantern exception and flood warning.
The fare and its exception share a passage; the flood warning is separate.
Check the evidence, not a required ranking or distance. The staged PDF test
also looks up `silver lantern` with Words after reopening the library.

It also indexes Tides, Signal and Patrols in one subscribed group and checks
that live Meaning hits resolve to the corresponding Markdown snapshots.

The comparison then indexes Salt and Iron in a temporary profile and reopens it.
It looks up `Roll d100 73` per book and across both, plus `release water?` and
`protect riches!` scoped to the relevant book and combined. Inspect the actual
request batches, top-three distances and citations. A missing row 73 in the
top three is a ranking observation, not a failed request. Each query repeats
under an exclusive generation grant without generating text; its fallback
must match independent Words and submit no embeddings.

For an opt-in Best Match comparison, the owned runtime also needs two
embedding slots, a GPU backend with cached Qwen3 Embedding 4B, and a
cached BGE reranker. With those available, run:

```bash
make test TEST_FILTER=owned::passage_best_match_via_provider_factory \
  WORKSPACE_TESTS='$(DOCUMENT_TEST) --nocapture' V=1
```

The test enriches an existing Standard index of harbor rules, checks all
four stages and opens the selected CSV record without assuming which
exception wins.

The example prints one JSON passage per line, progress and coverage on stderr.
A partial import can still have passages; the example exits nonzero for it.
The library distinguishes cancellation (no result), missing layout, conversion
failure and partial coverage. Check `Import::is_complete()` and `issues`;
conversion doesn't establish search readiness. Pass a fresh `CancelToken` on
retry. A running page may finish before cancellation takes effect.

Use a stable document UUID across editions. The revision hashes the exact file
bytes. Within an extraction, `item_ref` and optional zero-based grid row identify
a passage. For prose, `item_ref` anchors the first contributing Docling item.
A continuation within an item appends `@` and its zero-based character offset
in that rendered item. An unpaged passage has `location` instead of PDF regions:
`markdown_bytes` is a half-open UTF-8 range, `record` counts CSV records from 1,
and `sheet` gives a name and one-based row and first column. Use the grid index
to offset from that column. `header.columns` are converter labels, not proof
that row zero contains no data. For PDF use all `regions` for the page locations.
Check the quoted text against the cited revision when reopening;
item numbering can change with extraction software. Page numbers are one-based.
Each region retains the Docling box, origin and character span. Table rows cite
the table box, not invented cell rectangles. Column is the zero-based index into
`cells`. The geometric grid treats row zero as a header even on continuations,
so all rows are retained. `repeated_first_row` describes matching first rows on
adjacent pages; otherwise the header is `ambiguous`. Neither asserts meaning.
