//! #348 container experiment. Only reads its own temporary fixtures, never a live world.
use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::process::Command;
use std::time::Instant;
use u_forge_core::{Edge, ObjectId, ObjectMetadata};

const RELEASE: &str = include_str!(
    "../../../defaults/example_data/asterion/ontology/u-forge-default.v1.ontology.json"
);
const PACKAGE: &str = "ontology/u-forge-default.v1.ontology.json";

#[derive(Default)]
struct Graph {
    nodes: Vec<ObjectMetadata>,
    edges: Vec<Edge>,
}

fn fixture(copies: usize) -> Result<Graph> {
    let mut graph = Graph::default();
    let nodes = include_str!("../../../defaults/example_data/asterion/nodes.jsonl")
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<Vec<ObjectMetadata>>>()?;
    let edges = include_str!("../../../defaults/example_data/asterion/edges.jsonl")
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<Vec<Edge>>>()?;
    for i in 0..copies {
        // The fixture uses sequential low UUIDs. Keep the original at i=0
        // and make disjoint, still sorted copies without changing item keys.
        let id = |original: ObjectId| {
            ObjectId(uuid::Uuid::from_u128(
                original.0.as_u128() + 100 * i as u128,
            ))
        };
        graph.nodes.extend(nodes.iter().map(|node| ObjectMetadata {
            id: id(node.id),
            ..node.clone()
        }));
        graph.edges.extend(edges.iter().map(|edge| Edge {
            from: id(edge.from),
            to: id(edge.to),
            ..edge.clone()
        }));
    }
    Ok(graph)
}

fn compact(record: &impl Serialize) -> Result<String> {
    let mut value = serde_json::to_value(record)?;
    value.sort_all_objects();
    Ok(serde_json::to_string(&value)?)
}

// Common logical checksum: exact package bytes and canonical records in order.
#[derive(Default)]
struct Check {
    hash: Sha256,
    nodes: usize,
    edges: usize,
}

impl Check {
    fn add(&mut self, line: &str) {
        self.hash.update(line.as_bytes());
        self.hash.update(b"\n");
    }

    fn manifest(mut self, release: &str) -> Value {
        self.hash.update(release.as_bytes());
        json!({"benchmark_version":1,"nodes":self.nodes,"edges":self.edges,"sha256":format!("{:x}",self.hash.finalize())})
    }
}

fn encode(format: &str, graph: &Graph) -> Result<Value> {
    let mut check = Check {
        nodes: graph.nodes.len(),
        edges: graph.edges.len(),
        ..Check::default()
    };
    let mut nodes = graph.nodes.iter().map(compact);
    let mut edges = graph.edges.iter().map(compact);
    let tables: [(&str, &mut dyn Iterator<Item = Result<String>>); 2] =
        [("nodes", &mut nodes), ("edges", &mut edges)];
    match format {
        "sqlite" => {
            let mut db = Connection::open("world.db")?;
            let tx = db.transaction()?;
            for (table, records) in tables {
                tx.execute(
                    &format!("CREATE TABLE {table}(seq INTEGER PRIMARY KEY, record TEXT NOT NULL)"),
                    [],
                )?;
                let mut insert = tx.prepare(&format!("INSERT INTO {table}(record) VALUES (?)"))?;
                for record in records {
                    let line = record?;
                    check.add(&line);
                    insert.execute([line])?;
                }
            }
            let manifest = check.manifest(RELEASE);
            tx.execute("CREATE TABLE header(manifest TEXT, ontology TEXT)", [])?;
            tx.execute(
                "INSERT INTO header VALUES (?,?)",
                [&compact(&manifest)?, RELEASE],
            )?;
            tx.commit()?;
            Ok(manifest)
        }
        "json" => {
            let mut out = BufWriter::new(File::create("world.json")?);
            write!(out, "{{")?;
            for (table, records) in tables {
                write!(out, "\"{table}\":[")?;
                for (i, record) in records.enumerate() {
                    let line = record?;
                    check.add(&line);
                    write!(out, "{}{line}", if i == 0 { "" } else { "," })?;
                }
                write!(out, "],")?;
            }
            let manifest = check.manifest(RELEASE);
            writeln!(
                out,
                "\"manifest\":{manifest},\"ontology\":{}}}",
                serde_json::to_string(RELEASE)?
            )?;
            out.flush()?;
            Ok(manifest)
        }
        _ => {
            for (table, records) in tables {
                let mut out = BufWriter::new(File::create(format!("{table}.jsonl"))?);
                for record in records {
                    let line = record?;
                    check.add(&line);
                    writeln!(out, "{line}")?;
                }
                out.flush()?;
            }
            let manifest = check.manifest(RELEASE);
            fs::create_dir("ontology")?;
            fs::write(PACKAGE, RELEASE)?;
            fs::write("manifest.json", format!("{manifest}\n"))?;
            Ok(manifest)
        }
    }
}

#[derive(Deserialize)]
struct Document {
    manifest: Value,
    ontology: String,
    nodes: Vec<ObjectMetadata>,
    edges: Vec<Edge>,
}

fn read_rows<T: serde::de::DeserializeOwned>(
    db: Option<&Connection>,
    table: &str,
    mut accept: impl FnMut(T) -> Result<()>,
) -> Result<()> {
    if let Some(db) = db {
        let mut stmt = db.prepare(&format!("SELECT record FROM {table} ORDER BY seq"))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            accept(serde_json::from_str(row.get_ref(0)?.as_str()?)?)?;
        }
    } else {
        for line in BufReader::new(File::open(format!("{table}.jsonl"))?).lines() {
            accept(serde_json::from_str(&line?)?)?;
        }
    }
    Ok(())
}

fn read(format: &str, load: bool) -> Result<(Graph, Value)> {
    let mut graph = Graph::default();
    let mut check = Check::default();
    let (manifest, release) = if format == "json" {
        let doc: Document = serde_json::from_slice(&fs::read("world.json")?)?;
        graph = Graph {
            nodes: doc.nodes,
            edges: doc.edges,
        };
        (doc.manifest, doc.ontology)
    } else {
        let db = (format == "sqlite")
            .then(|| Connection::open_with_flags("world.db", OpenFlags::SQLITE_OPEN_READ_ONLY))
            .transpose()?;
        read_rows(db.as_ref(), "nodes", |node| {
            if load {
                graph.nodes.push(node);
            } else {
                check.nodes += 1;
                check.add(&compact(&node)?);
            }
            Ok(())
        })?;
        read_rows(db.as_ref(), "edges", |edge| {
            if load {
                graph.edges.push(edge);
            } else {
                check.edges += 1;
                check.add(&compact(&edge)?);
            }
            Ok(())
        })?;
        if let Some(db) = db {
            let (manifest, release): (String, String) =
                db.query_row("SELECT manifest,ontology FROM header", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;
            (serde_json::from_str(&manifest)?, release)
        } else {
            (
                serde_json::from_slice(&fs::read("manifest.json")?)?,
                fs::read_to_string(PACKAGE)?,
            )
        }
    };
    if !load {
        if format == "json" {
            check.nodes = graph.nodes.len();
            check.edges = graph.edges.len();
            for n in &graph.nodes {
                check.add(&compact(n)?);
            }
            for e in &graph.edges {
                check.add(&compact(e)?);
            }
        }
        ensure!(check.manifest(&release) == manifest, "integrity mismatch");
    }
    ensure!(release == RELEASE);
    Ok((graph, manifest))
}

fn peak_kib() -> String {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmHWM:"))?
                .split_whitespace()
                .nth(1)
                .map(String::from)
        })
        .unwrap_or_else(|| "n/a".into())
}

fn worker(format: &str, phase: &str, copies: usize) -> Result<()> {
    let mut graph = if phase == "encode" {
        fixture(copies)?
    } else {
        Graph::default()
    };
    let start = Instant::now();
    let manifest = if phase == "encode" {
        encode(format, &graph)?
    } else {
        let (result, manifest) = read(format, phase == "load")?;
        graph = result;
        manifest
    };
    let ms = start.elapsed().as_secs_f64() * 1000.;
    let peak = peak_kib();
    if phase == "load" {
        let expected = fixture(copies)?;
        ensure!(
            graph.nodes == expected.nodes && graph.edges == expected.edges,
            "round trip mismatch"
        );
    }
    println!("{phase}: {ms:.2} ms, {peak} KiB; {}", manifest["sha256"]);
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if let [format, phase, copies] = &args[..] {
        ensure!(matches!(format.as_str(), "json" | "jsonl" | "sqlite"));
        ensure!(matches!(phase.as_str(), "encode" | "validate" | "load"));
        ensure!(matches!(copies.as_str(), "1" | "1000"));
        if phase == "encode" {
            fs::create_dir("sample")?;
        }
        std::env::set_current_dir("sample")?;
        return worker(format, phase, copies.parse()?);
    }
    for copies in [1, 1000] {
        for format in ["jsonl", "json", "sqlite"] {
            let dir = tempfile::tempdir()?;
            println!("{copies} x Asterion Station, {format}");
            for phase in ["encode", "validate", "load"] {
                ensure!(
                    Command::new(std::env::current_exe()?)
                        .current_dir(dir.path())
                        .args([format, phase, &copies.to_string()])
                        .status()?
                        .success()
                );
            }
            let sample = dir.path().join("sample");
            let mut bytes = 0;
            for file in fs::read_dir(&sample)? {
                let meta = file?.metadata()?;
                if meta.is_file() {
                    bytes += meta.len();
                }
            }
            if format == "jsonl" {
                bytes += fs::metadata(sample.join(PACKAGE))?.len();
            }
            println!("{bytes} bytes");
        }
    }
    Ok(())
}
