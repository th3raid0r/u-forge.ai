# Eel Gate: choosing a handoff container

For [#348](https://github.com/th3raid0r/u-forge.ai/issues/348), **use the JSONL directory**. A GM can find both Witness assets with one text search and inspect their links by UUID. A reader can check one record at a time without SQL or a custom JSON array visitor. On the large graph the directory used about 4.6 MiB peak RSS for the integrity pass, versus 37 MiB for the single-document reader. The timings are too close to choose on speed alone.

## Repeat the comparison

From the repository root, with the locked Rust dependencies available:

```sh
make compare-handoff
```

The [Rust example](../../../../crates/u-forge-core/examples/handoff_comparison.rs) uses temporary files only. The [small graph](../../../../defaults/example_data/eel-gate/) has 16 nodes and 31 edges across all eight types. It includes two differently marked Witness assets, one unbound, and recording events linking Siv to ochre 18 and the old pledge, Orra to cobalt 17 and the ruling. Current carriers are reversed. Two `completes` edges reach different keys in Siv's reordered objectives; a weighted `targets` link starts at one of those keys. Other records cover a calendar transition, scoped rule exception, refuted rumor and skipped scene alongside unresolved items.

The large graph repeats the hearing 1,000 times with disjoint UUIDs (16,000 nodes, 31,000 edges). This stresses repeated names, nested values and anchored links, not high-degree hubs or unusually large records. Each candidate carries **one** byte-exact [proposal release](package/sine-nomine.v1.ontology.json), including its icons. No archive or compression is involved.

| Graph | Container | Bytes | Encode ms | Validate ms | Load ms | Peak KiB: encode / validate / load |
|---|---|---:|---:|---:|---:|---:|
| Small | JSONL directory | 65,002 | 1.06 | 1.68 | 0.41 | 4,496 / 4,564 / 4,524 |
| Small | JSON document | 70,658 | 2.62 | 1.79 | 0.86 | 4,596 / 4,660 / 4,436 |
| Small | SQLite | 86,016 | 1.45 | 2.17 | 0.57 | 6,320 / 6,088 / 6,228 |
| Large | JSONL directory | 10,614,448 | 459.66 | 760.06 | 303.91 | 28,756 / 4,684 / 29,028 |
| Large | JSON document | 10,620,104 | 467.29 | 758.05 | 296.02 | 28,796 / 37,980 / 37,736 |
| Large | SQLite | 11,481,088 | 504.41 | 775.77 | 312.44 | 31,220 / 6,956 / 32,700 |

One local run, Linux x86-64, rustc 1.100.1, dev profile. Each phase runs in a fresh process; peak is Linux `VmHWM` including process overhead (`n/a` if unavailable). Reads follow writes without clearing caches. Sizes are file lengths after close, not filesystem allocations. SQLite commits one transaction; text writers flush without a durability barrier. These are illustrative measurements, not latency targets.

- **Encode** starts with the same sorted typed graph in memory, excluded from time but included in peak RSS. Each `ObjectMetadata` and `Edge` goes through `serde_json::to_value`, recursive object-key sorting and compact serialization. Array order is retained.
- **Validate** decodes typed records and checks a common benchmark manifest: version, counts and SHA-256 of ordered node then edge records (each followed by LF), then exact release bytes. It also compares the release to the embedded original. Both sizes yielded matching logical hashes across all three containers.
- **Load** independently decodes into typed vectors. After sampling time and memory, the example compares every node and edge, in order, against a freshly generated fixture. This checks more than counts: swapping recordings would change the result.

This is a **container benchmark**, not an importer or a production manifest example. It neither measures nor replaces core schema and endpoint validation, input limits, per-file integrity checks, consistent snapshot capture, workspace publication or database reopening. Do not feed benchmark outputs to production readers.

## What a cold reader needs

| Container | Offline inspection and one changed mark | Streaming and evolution |
|---|---|---|
| `manifest.json`, `ontology/sine-nomine.v1.ontology.json`, `nodes.jsonl`, `edges.jsonl` | Search `nodes.jsonl` for `"name":"Witness"`, then search `edges.jsonl` for either UUID. One node line and the manifest digest change. Copy all four files together. | Read the manifest before scanning lines. Gate new required features there; preserve the release as an independently inspectable file. |
| One versioned JSON document | One file and any JSON parser. Filter `.nodes[]` by name, then `.edges[]` by ID. The compact document is one changed line; pretty-print both sides for useful diffs. The ontology is an escaped string to preserve exact bytes. | Ordinary typed deserialization here materializes both arrays. Streaming is possible with a dedicated reader; put version and feature requirements first for early rejection. |
| Portable logical SQLite | One file, no live database tables or extensions. Use SQLite to select `record` from `nodes` or `edges` ordered by `seq`; filter with JSON functions or a client parser. Diff ordered dumps, not binary pages. | A read-only cursor streams rows. Check the `header` version before interpreting tables. New required table layouts need an explicit reader contract. No graph indexes were added for this sequential workload. |

All three can carry the same facts. A new required feature such as anchored endpoints must make an older reader stop, not silently drop a key. The directory gets that reviewable boundary without requiring a database client or treating a nested document as a stream.
