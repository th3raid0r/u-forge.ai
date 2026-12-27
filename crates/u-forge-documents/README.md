# Inspect PDF passages

`PdfImporter` takes a library UUID and a PDF byte snapshot, not a world or a
path to a database. Keep it on a blocking worker to reuse the Docling pipeline.
This slice returns evidence in memory; it does not store, index or publish it.

`make test-documents` runs model-free tests and Clippy. For real digital PDFs,
use the CPU [Docling layout model](https://github.com/docling-project/docling.rs/blob/v2.127.1/docs/MODELS.md).
The Rust build downloads ONNX Runtime via `ort-sys`; PDFium, OCR, TableFormer,
a tokenizer and a running server are not needed. The layout model is a separate
runtime asset. For example, from the checkout root:

```sh
export DOCLING_LAYOUT_ONNX="$PWD/target/layout_heron_int8.onnx"
mkdir -p target
curl -fL https://github.com/docling-project/docling.rs/releases/download/models-v1/layout_heron_int8.onnx \
  -o "$DOCLING_LAYOUT_ONNX"
make test-document-pdfs
make inspect-pdf DOCUMENT_ID=67d7747f-eab0-47c6-8beb-52727d6eb1aa \
  PDF=benchmarks/documents/Salt.pdf | jq 'select(.table.cells[0] == "73")'
```

`test-document-pdfs` needs `jq` and an executable temporary directory. It runs
from an unrelated working directory, first without the asset and then with
`.models/layout_heron_int8.onnx` beside the staged binary and no environment
override. This exercises Docling's own lookup, not AppImage distribution.

The example prints one JSON passage per line, progress and coverage on stderr.
A partial import can still have passages; the example exits nonzero for it.
The library distinguishes cancellation (no result), missing layout, conversion
failure and partial coverage. Check `Import::is_complete()` and `issues`;
conversion doesn't establish search readiness. Pass a fresh `CancelToken` on
retry. A running page may finish before cancellation takes effect.

Use a stable document UUID across editions. The revision hashes the exact PDF
bytes. Within an extraction, `item_ref` and optional zero-based grid row identify
a passage. Check the quoted text against the cited revision when reopening;
item numbering can change with extraction software. Page numbers are one-based.
Each region retains the Docling box, origin and character span. Table rows cite
the table box, not invented cell rectangles. Column is the zero-based index into
`cells`. The geometric grid treats row zero as a header even on continuations,
so all rows are retained. `repeated_first_row` describes matching first rows on
adjacent pages; otherwise the header is `ambiguous`. Neither asserts meaning.
