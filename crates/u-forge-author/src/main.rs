use clap::{Arg, Command, value_parser};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::{path::PathBuf, process::ExitCode};
use u_forge_author::{Issue, Session, Workspace, WorkspaceBinding};
use u_forge_core::queue::CancellationToken;

fn command() -> Command {
    let mut cli = Command::new("u-forge-author")
        .about("Author a scratch universe. Pass one JSON object per operation.")
        .arg(
            Arg::new("workspace")
                .long("workspace")
                .required(true)
                .value_parser(value_parser!(PathBuf)),
        )
        .subcommand_required(true)
        .subcommand(
            Command::new("session")
                .about("Read JSON lines {operation,arguments} until EOF")
                .arg(
                    Arg::new("author-schema")
                        .long("author-schema")
                        .value_name("EXPORT_DIR")
                        .help("Enable schema authoring with this existing output directory")
                        .value_parser(value_parser!(PathBuf)),
                ),
        )
        .subcommand(Command::new("status").about("Show the installed package and revision"));
    for (name, help) in [
        (
            "init",
            "Create from snapshot {source,file}, legacy {source,directory,ontology} or package {source,directory,target}",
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
        (
            "viewpoint",
            "Read available context {viewpoint_id,subject_id?,offset?}",
        ),
        ("edges", "Read incident edges {id,offset?}"),
        (
            "insert",
            "Commit a node {expected_revision,object_type,name,properties}",
        ),
        (
            "connect",
            "Commit an edge {expected_revision,from,to,edge_type,from_anchor?,to_anchor?,metadata?,request_id?}",
        ),
        (
            "update_properties",
            "Update properties {request_id,expected_revision,expected_fact_version,id,change}",
        ),
        (
            "update_relationship",
            "Replace metadata on an exact guarded edge; use edges for direction and selectors",
        ),
        (
            "unlink",
            "Remove an exact guarded edge; use edges for direction and selectors",
        ),
        (
            "replace_relationship",
            "Replace one edge {request_id,expected_revision,expected_fact_version,from,old_to,new_to,edge_type}",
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

fn parse<T: DeserializeOwned>(json: &str) -> Result<T, Issue> {
    serde_json::from_str(json).map_err(|e| Issue::new("invalid_request", e.to_string()))
}

fn present(value: impl Serialize) -> Result<String, Issue> {
    serde_json::to_string(&value).map_err(|e| Issue::new("output", e.to_string()))
}

fn run(args: clap::ArgMatches) -> Result<String, Issue> {
    let root = args.get_one::<PathBuf>("workspace").expect("required");
    let (name, args) = args.subcommand().expect("required");
    let input = if name == "status" {
        "{}"
    } else {
        args.get_one::<String>("JSON").map_or("{}", String::as_str)
    };
    let world = if name == "init" {
        Workspace::initialize(root, parse(input)?)
    } else {
        Workspace::open(root)
    }
    .map_err(|e| Issue::new("workspace", format!("{e:#}")))?;
    if name == "init" {
        return present(world.status()?);
    }
    data(&world, name, input)
}

fn data(world: &Workspace, name: &str, input: &str) -> Result<String, Issue> {
    match name {
        "status" => {
            parse::<Empty>(input)?;
            present(world.status()?)
        }
        "types" => present(world.types(parse(input)?)),
        "describe" => present(world.describe(parse(input)?)?),
        "relationship" => present(world.relationship(parse(input)?)?),
        "targets" => present(world.targets(parse(input)?)?),
        "find" => present(world.find(parse(input)?)?),
        "node" => present(world.node(parse(input)?)?),
        "edges" => present(world.edges(parse(input)?)?),
        "insert" => present(world.insert(parse(input)?)?),
        "viewpoint" => present(world.viewpoint(parse(input)?)?),
        "connect" => present(world.connect(parse(input)?, &CancellationToken::new())?),
        "update_relationship" => {
            present(world.update_relationship(parse(input)?, &CancellationToken::new())?)
        }
        "unlink" => present(world.unlink(parse(input)?, &CancellationToken::new())?),
        "update_properties" => {
            present(world.update_properties(parse(input)?, &CancellationToken::new())?)
        }
        "replace_relationship" => {
            present(world.replace_relationship(parse(input)?, &CancellationToken::new())?)
        }
        _ => Err(Issue::new("invalid_request", "Unknown operation")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    operation: String,
    arguments: Value,
}

fn session(args: &clap::ArgMatches, options: &clap::ArgMatches) -> Result<(), Issue> {
    let binding = WorkspaceBinding::bind(
        args.get_one::<PathBuf>("workspace")
            .expect("required")
            .clone(),
    )?;
    let mut session = Session::launch(
        binding.clone(),
        options.get_one::<PathBuf>("author-schema").cloned(),
    )?;
    let mut handle = |line: &str| -> Result<String, Issue> {
        let request: Request = parse(line)?;
        if request.operation.ends_with("_draft") || request.operation == "export_release" {
            present(session.execute(parse(line)?)?)
        } else {
            data(
                &binding.reopen()?,
                &request.operation,
                &request.arguments.to_string(),
            )
        }
    };
    let mut stdout = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let reply = handle(&line.map_err(anyhow::Error::from)?)
            .unwrap_or_else(|error| json!({"error":error}).to_string());
        writeln!(stdout, "{reply}")
            .and_then(|_| stdout.flush())
            .map_err(anyhow::Error::from)?;
    }
    Ok(())
}

fn main() -> ExitCode {
    let result = match command().try_get_matches() {
        Ok(args) => {
            if let Some(options) = args.subcommand_matches("session") {
                match session(&args, options) {
                    Ok(()) => return ExitCode::SUCCESS,
                    Err(error) => Err(error),
                }
            } else {
                run(args)
            }
        }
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
