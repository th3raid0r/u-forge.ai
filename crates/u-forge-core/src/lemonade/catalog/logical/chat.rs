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
            r"(?i)(?:-(?:MTP|DFlash2?|Hybrid-Q2Q4|IQ2XXS|MXFP4?|FP(?:8|16)|",
            r"(?:UD-)?Q[1-8]K?(?:[_-](?:K|M|S|XL|XS|0|1))*))*-",
            r"(?<engine>GGUF|HRX|Gufo|Loom|NPU|Halogen|DS4|",
            r"ROCmFP4(?:-STRIX)?(?:-MTP)?|vLLM(?:-(?:high|low)conc)?)$"
        ))
        .unwrap()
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
    static VERSION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([a-z]+)-([0-9]+(?:\.[0-9]+)*)(-|$)").unwrap());
    let lower = name.to_ascii_lowercase();
    let version = VERSION.replace(&lower, "$1$2$3");
    if let Some(base) = version.strip_suffix("-instruct") {
        return format!("{base}-it");
    }
    version.into_owned()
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
    for name in index.by_artifact.values_mut() {
        *name = index.spelling[&key(name)];
    }
    index
});

// FLM publishes a family:variant handle, not a repository. Require the
// corresponding wire spelling before interpreting the handle's token order.
fn flm<'a>(wire: &'a str, main: &str) -> Option<(String, &'a str)> {
    static HANDLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^[a-z][a-z0-9.]*(?:-[a-z0-9.]+)*:[a-z0-9.]+(?:-[a-z0-9.]+)*$").unwrap()
    });
    static ACTIVE_SIZE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[0-9]+(?:\.[0-9]+)?b-a[0-9]+(?:\.[0-9]+)?b$").unwrap());
    static VL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([0-9])vl$").unwrap());
    let display = wire.strip_suffix("-FLM")?;
    if !HANDLE.is_match(main) || !display.eq_ignore_ascii_case(&main.replace(':', "-")) {
        return None;
    }
    // A draft handle may omit tuning or even use a different family name.
    // Only trust the declared base after corroborating the original wire.
    let base = include_str!("flm-bases.tsv")
        .lines()
        .filter_map(|row| row.split_once('\t'))
        .find_map(|(draft, base)| (draft == main).then_some(base))
        .unwrap_or(main);
    let lower = base.to_ascii_lowercase();
    let (family, size) = lower.split_once(':')?;
    let family = without_draft(family);
    let size = without_draft(size);
    let (family, tuning) = if let Some(base) = family.strip_suffix("-it") {
        (base, "-it")
    } else if let Some(base) = family.strip_suffix("-tk") {
        (base, "-thinking")
    } else if ACTIVE_SIZE.is_match(size) {
        (family.strip_suffix("-moe").unwrap_or(family), "")
    } else {
        (family, "")
    };
    let family = VL.replace(family, "$1-vl");
    Some((key(&format!("{family}-{size}{tuning}")), display))
}

fn without_draft(name: &str) -> &str {
    ["-mtp", "-dflash2", "-dflash"]
        .into_iter()
        .find_map(|tag| name.strip_suffix(tag))
        .unwrap_or(name)
}

// New registrations need independent agreement from a recognized publisher,
// package and wire. Do not generalize arbitrary files in multi-model repos.
fn corroborated<'a>(recipe: &str, wire: &'a str, main: &str) -> Option<(String, &'a str)> {
    static STEM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9]*(?:[-.][a-zA-Z0-9]+)*$").unwrap());
    static QUANT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|-)(?:UD-)?(?:I?Q[1-8](?:_(?:0|1|K|M|S|XS|XXS|XL))*|MXFP4|BF16|F16)(?:\.gguf)?$")
            .unwrap()
    });
    static RAI: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:-mobius-int4)?_rai_[0-9]+(?:\.[0-9]+)*_npu$").unwrap()
    });
    if wire.starts_with("user.") {
        return None;
    }
    if recipe == "flm" {
        return flm(wire, main);
    }
    // Some discovery rows append the selector after GGUF. Only remove
    // that suffix if the checkpoint independently names the same selector.
    let wire = if recipe == "llamacpp"
        && let Some((_, quant)) = wire.rsplit_once("-GGUF-")
    {
        if main.rsplit_once(':')?.1 != quant || QUANT.find(quant)?.start() != 0 {
            return None;
        }
        wire.strip_suffix(quant)?.strip_suffix('-')?
    } else {
        wire
    };
    let stem = unpack(recipe, wire)?;
    if !STEM.is_match(stem) {
        return None;
    }
    let (owner, package) = main.split_once('/')?;
    let package = package.to_ascii_lowercase();
    let artifact = match (recipe, owner) {
        (
            "llamacpp" | "llamacpp-hrx" | "gufo",
            "unsloth" | "ggml-org" | "bartowski" | "lmstudio-community",
        ) => {
            let (repo, file) = package.split_once(':')?;
            let quant = QUANT.find(file)?;
            let repo = repo.strip_suffix("-gguf")?;
            if quant.start() != 0
                && (!file.ends_with(".gguf")
                    || key(without_draft(&file[..quant.start()])) != key(without_draft(repo)))
            {
                return None;
            }
            repo
        }
        ("loom", "loom-fun") => {
            let repo = package.strip_suffix("-loom")?;
            let repo = ["unsloth-", "ggml-org-", "bartowski-", "lmstudio-community-"]
                .into_iter()
                .find_map(|prefix| repo.strip_prefix(prefix))
                .unwrap_or(repo);
            QUANT.find(repo).map_or(repo, |q| &repo[..q.start()])
        }
        ("ryzenai-llm", "amd") => &package[..RAI.find(&package)?.start()],
        _ => return None,
    };
    let identity = key(stem);
    (identity == key(without_draft(artifact))).then_some((identity, stem))
}

pub(super) fn identify<'a>(
    model: &'a CatalogModel,
    checkpoint: &str,
) -> Option<(LogicalModelId, &'a str, IdentityEvidence)> {
    let recipe = model.recipe.as_str();
    if model
        .registry_source
        .as_deref()
        .is_some_and(|s| !matches!(s, "huggingface" | "modelscope"))
    {
        return None;
    }
    let (main, evidence) = match INDEX.by_wire.get(model.id.as_str()) {
        Some(&(expected, main)) if expected == recipe && checkpoint.is_empty() => {
            (main, IdentityEvidence::KnownRegistration)
        }
        Some(&pair) if pair != (recipe, checkpoint) => return None,
        _ => (checkpoint, IdentityEvidence::KnownCheckpoint),
    };
    let name = if let Some(&name) = INDEX.by_artifact.get(&(recipe, main)) {
        name
    } else {
        let (identity, display) = corroborated(recipe, &model.id, main)?;
        let Some(&name) = INDEX.spelling.get(&identity) else {
            return Some((LogicalModelId(identity), display, evidence));
        };
        name
    };
    // Only preserve the pre-existing no-checkpoint contract. New identities
    // require affirmative artifact evidence, even for familiar wire names.
    if checkpoint.is_empty() && !matches!(name, "gemma-4-E4B-it" | "Qwen4-35B-A3B") {
        return None;
    }
    Some((LogicalModelId(name.into()), name, evidence))
}
