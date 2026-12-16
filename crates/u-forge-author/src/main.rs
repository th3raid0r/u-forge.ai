use clap::{Arg, Command, value_parser};
use serde::{Serialize, de::DeserializeOwned};
use std::{path::PathBuf, process::ExitCode};
use u_forge_author::{Issue, Workspace};

fn command() -> Command {
    let mut cli = Command::new("u-forge-author")
        .about("Author a fixed-schema scratch world. Pass one JSON object per operation.")
        .arg(
            Arg::new("workspace")
                .long("workspace")
                .required(true)
                .value_parser(value_parser!(PathBuf)),
        )
        .subcommand_required(true)
        .subcommand(Command::new("status").about("Show the installed package and revision"));
    for (name, help) in [
        (
            "init",
            "Create a new directory from legacy {source,directory,ontology} or package {source,directory,target}",
        ),
        ("types", "List object and edge labels {offset?}"),
        ("describe", "Inspect fields and icon {object_type}"),
        ("relationship", "Inspect directed constraints {edge_type}"),
        (
            "targets",
            "List legal target types {source_type,edge_type,offset?}",
        ),
        ("find", "Find all exact name candidates {name,offset?}"),
        ("node", "Read one node {id}"),
        ("edges", "Read incident edges {id,offset?}"),
        (
            "insert",
            "Commit a node {expected_revision,object_type,name,properties}",
        ),
        (
            "connect",
            "Commit an edge {expected_revision,from,to,edge_type}",
        ),
    ] {
        cli = cli.subcommand(
            Command::new(name)
                .about(help)
                .arg(Arg::new("JSON").required(name != "types")),
        );
    }
    cli
}

fn parse<T: DeserializeOwned>(args: &clap::ArgMatches) -> Result<T, Issue> {
    let json = args.get_one::<String>("JSON").map_or("{}", String::as_str);
    serde_json::from_str(json).map_err(|e| Issue::new("invalid_request", e.to_string()))
}

fn present(value: impl Serialize) -> Result<String, Issue> {
    serde_json::to_string(&value).map_err(|e| Issue::new("output", e.to_string()))
}

fn run(args: clap::ArgMatches) -> Result<String, Issue> {
    let root = args.get_one::<PathBuf>("workspace").expect("required");
    let (name, input) = args.subcommand().expect("required");
    let world = if name == "init" {
        Workspace::initialize(root, parse(input)?)
    } else {
        Workspace::open(root)
    }
    .map_err(|e| Issue::new("workspace", format!("{e:#}")))?;
    match name {
        "init" | "status" => present(world.status()?),
        "types" => present(world.types(parse(input)?)),
        "describe" => present(world.describe(parse(input)?)?),
        "relationship" => present(world.relationship(parse(input)?)?),
        "targets" => present(world.targets(parse(input)?)?),
        "find" => present(world.find(parse(input)?)?),
        "node" => present(world.node(parse(input)?)?),
        "edges" => present(world.edges(parse(input)?)?),
        "insert" => present(world.insert(parse(input)?)?),
        "connect" => present(world.connect(parse(input)?)?),
        _ => unreachable!("clap subcommand"),
    }
}

fn main() -> ExitCode {
    let result = match command().try_get_matches() {
        Ok(args) => run(args),
        Err(error) if !error.use_stderr() => error.exit(),
        Err(error) => Err(Issue::new("usage", error.to_string())),
    };
    match result {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(issue) => {
            println!("{}", serde_json::json!({"error": issue}));
            ExitCode::FAILURE
        }
    }
}
