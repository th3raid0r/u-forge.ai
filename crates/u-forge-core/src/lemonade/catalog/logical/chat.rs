//! Offline chat evidence. See docs/logical-catalog.md for pin regeneration.
use std::{collections::HashMap, sync::LazyLock};

use regex::Regex;

use super::{CatalogModel, IdentityEvidence, LogicalModelId};

const PIN: &str = include_str!("chat.tsv");

fn rows() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    PIN.lines().map(|line| {
        let (recipe, rest) = line.split_once('\t').unwrap();
        let (wire, main) = rest.split_once('\t').unwrap();
        (recipe, wire, main)
    })
}

// Only peel a package belonging to the declared recipe, never a model token
// in the middle of a name. Quantization and draft tags precede the engine.
fn unpack<'a>(recipe: &str, wire: &'a str) -> Option<&'a str> {
    static PACKAGE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
        r"(?i)(?:-(?:MTP|Hybrid-Q2Q4|IQ2XXS|MXFP4?|FP(?:8|16)|(?:UD-)?Q[1-8]K?(?:[_-](?:K|M|S|XL|XS|0|1))*))*-",
        r"(?<engine>GGUF|HRX|Gufo|Loom|NPU|Halogen|DS4|ROCmFP4(?:-STRIX)?(?:-MTP)?|vLLM(?:-(?:high|low)conc)?)$"
    )).unwrap()
    });
    let package = PACKAGE.captures(wire)?;
    let expected = match recipe {
        "llamacpp" => "gguf",
        "llamacpp-hrx" => "hrx",
        "ryzenai-llm" => "npu",
        "rocmfpx" => "rocmfp4",
        "gufo" | "loom" | "ds4" | "halogen" | "vllm" => recipe,
        _ => return None,
    };
    let engine = package["engine"].split('-').next()?;
    let stem = &wire[..package.get(0)?.start()];
    (!stem.is_empty() && engine.eq_ignore_ascii_case(expected)).then_some(stem)
}

fn key(name: &str) -> String {
    // First family/version separator only (Qwen-2.5 vs Qwen2.5). Keep
    // decimals, sizes, revisions, training and modality in their original order.
    static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([a-z]+)-([0-9])").unwrap());
    VERSION
        .replace(&name.to_ascii_lowercase(), "$1$2")
        .into_owned()
}

#[derive(Default)]
struct Index {
    by_wire: HashMap<&'static str, (&'static str, &'static str)>,
    by_artifact: HashMap<(&'static str, &'static str), &'static str>,
    spelling: HashMap<String, &'static str>,
}

static INDEX: LazyLock<Index> = LazyLock::new(|| {
    let mut index = Index::default();
    // An exact shared main may have a test alias or an abbreviated wire
    // name. Prefer the sibling whose stem agrees with the GGUF repository.
    // Never join on repository alone: different files can even differ in modality.
    let mut names = HashMap::new();
    for (recipe, wire, main) in rows() {
        let stem = unpack(recipe, wire).unwrap_or(wire);
        let repo = main
            .split_once('/')
            .and_then(|(_, path)| path.split_once(':'))
            .and_then(|(repo, _)| repo.strip_suffix("-GGUF"));
        let rank = (repo.is_some_and(|r| r.eq_ignore_ascii_case(stem)), stem);
        let best = names.entry(main).or_insert(rank);
        *best = (*best).max(rank);
    }
    for (recipe, wire, main) in rows() {
        let stem = names[main].1;
        index.by_wire.insert(wire, (recipe, main));
        index.by_artifact.insert((recipe, main), stem);
        // Deterministic even when the pin contains multiple capitalizations.
        let spelling = index.spelling.entry(key(stem)).or_insert(stem);
        *spelling = (*spelling).max(stem);
    }
    index
});

pub(super) fn identify<'a>(
    model: &'a CatalogModel,
    checkpoint: &str,
) -> Option<(LogicalModelId, &'a str, IdentityEvidence)> {
    let recipe = model.recipe.as_str();
    let (main, evidence) = match INDEX.by_wire.get(model.id.as_str()) {
        Some(&(expected, main)) if expected == recipe && checkpoint.is_empty() => {
            (main, IdentityEvidence::KnownRegistration)
        }
        Some(&pair) if pair != (recipe, checkpoint) => return None,
        _ => (checkpoint, IdentityEvidence::KnownCheckpoint),
    };
    let stem = INDEX.by_artifact.get(&(recipe, main))?;
    let name = INDEX.spelling[&key(stem)];
    // Only preserve the pre-existing no-checkpoint contract. New identities
    // require affirmative artifact evidence, even for familiar wire names.
    if checkpoint.is_empty() && !matches!(name, "gemma-4-E4B-it" | "Qwen4-35B-A3B") {
        return None;
    }
    Some((LogicalModelId(name.into()), name, evidence))
}
