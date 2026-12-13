//! The reviewed projection is also the allowlist. Compare in memory; never
//! serialize the manifest or interpolate candidate strings into diagnostics.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;

const BASELINE: &str = include_str!("route_contract/2026.50.10.json");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    adapter: String,
    method: String,
    path: String,
    prefixes: String,
    request_format: String,
    error_format: String,
    #[serde(default)]
    args: BTreeMap<String, Value>,
    #[serde(default)]
    undocumented_args: Vec<String>,
    responses: BTreeMap<String, Value>,
    #[serde(default)]
    errors: Vec<(u16, String)>,
}

pub(crate) fn check(routes: &[Value]) -> Result<()> {
    let baseline: Vec<Route> = serde_json::from_str(BASELINE)?;
    ensure!(!baseline.is_empty(), "empty route baseline");
    let mut changes = Vec::new();
    for expected in &baseline {
        if let Err(error) = expected.compare(routes) {
            changes.push(format!(
                "{} ({} {} {}): {error:#}",
                expected.adapter, expected.method, expected.prefixes, expected.path
            ));
        }
    }
    ensure!(
        changes.is_empty(),
        "Hold the pin. Adapt the affected caller or verify its fallback before revising the baseline:\n{}",
        changes.join("\n")
    );
    println!(
        "{} consumed route contracts match the reviewed baseline",
        baseline.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests;

impl Route {
    fn compare(&self, routes: &[Value]) -> Result<()> {
        // Route IDs and registration order are documentation details.
        let route = routes
            .iter()
            .find(|route| {
                route["prefixes"] == self.prefixes
                    && contains(&route["methods"], &self.method)
                    && contains(&route["paths"], &self.path)
            })
            .context("missing method/path or changed prefix")?;
        ensure!(
            route["request_format"] == self.request_format,
            "changed request format"
        );
        ensure!(
            route["error_format"] == self.error_format,
            "changed error format"
        );

        let args = route["args"].as_array().context("missing argument list")?;
        for (name, expected) in &self.args {
            let arg = args
                .iter()
                .find(|a| a["name"] == *name)
                .with_context(|| format!("missing consumed argument {name}"))?;
            for field in ["in", "required", "supported", "forwarded"] {
                ensure!(
                    arg[field] == expected[field],
                    "argument {name}: changed {field}"
                );
            }
            schema(&expected["schema"], &arg["schema"])
                .with_context(|| format!("argument {name}"))?;
        }
        for arg in args {
            let name = arg["name"].as_str().context("unnamed argument")?;
            ensure!(
                self.args.contains_key(name) || arg["required"] == false,
                "new required argument; update the request"
            );
        }
        for name in &self.undocumented_args {
            ensure!(
                !args.iter().any(|a| a["name"] == *name),
                "previously undocumented argument {name}: review support and retire the exception"
            );
        }
        for (format, expected) in &self.responses {
            let response = route["responses"]
                .as_array()
                .and_then(|rs| rs.iter().find(|r| r["format"] == *format))
                .with_context(|| format!("missing {format} response format"))?;
            schema(expected, &response["schema"]).with_context(|| format!("{format} response"))?;
        }
        for (status, code) in &self.errors {
            ensure!(
                route["errors"].as_array().is_some_and(|errors| errors
                    .iter()
                    .any(|e| e["status"] == *status && e["code"] == *code)),
                "missing HTTP {status} error {code}"
            );
        }
        Ok(())
    }
}

fn contains(values: &Value, name: &str) -> bool {
    values
        .as_array()
        .is_some_and(|items| items.iter().any(|v| v == name))
}

// Compare just the schema facts the adapter uses, not full JSON Schema
// equivalence. An empty object means we only consume the response format.
fn schema(expected: &Value, actual: &Value) -> Result<()> {
    if expected.is_null() || expected.as_object().is_some_and(|m| m.is_empty()) {
        return Ok(());
    }
    if let Some(variants) = expected["oneOf"].as_array() {
        let candidates = actual["oneOf"]
            .as_array()
            .context("missing response variants")?;
        for variant in variants {
            // Keep each consumed shape together: do not join evidence from
            // e.g. two different load acknowledgements.
            if candidates.iter().any(|c| schema(variant, c).is_ok()) {
                continue;
            }
            // Surface a concrete field when the variant is still identifiable.
            let required = &variant["required"];
            if let Some(candidate) = candidates.iter().find(|c| {
                required.as_array().is_some_and(|names| {
                    names
                        .iter()
                        .all(|name| c["properties"].get(name.as_str().unwrap()).is_some())
                })
            }) {
                schema(variant, candidate)?;
            }
            bail!("missing response variant requiring {required}");
        }
        return Ok(());
    }
    for field in [
        "const",
        "format",
        "minimum",
        "maximum",
        "minLength",
        "maxLength",
        "minItems",
        "maxItems",
    ] {
        ensure!(expected.get(field) == actual.get(field), "changed {field}");
    }
    if let Some(types) = expected["type"].as_array() {
        ensure!(
            actual["type"]
                .as_array()
                .is_some_and(|a| a.len() == types.len() && types.iter().all(|t| a.contains(t))),
            "changed type"
        );
    } else {
        ensure!(actual["type"] == expected["type"], "changed type");
    }
    if let Some(values) = expected["enum"].as_array() {
        ensure!(
            actual["enum"]
                .as_array()
                .is_some_and(|a| values.iter().all(|v| a.contains(v))),
            "missing consumed enum value"
        );
    } else {
        ensure!(actual.get("enum").is_none(), "new enum restriction");
    }
    for key in ["items", "additionalProperties"] {
        if let Some(child) = expected.get(key) {
            schema(child, &actual[key]).context(key)?;
        }
    }
    // Our map decoders consume every value. JSON Schema's additionalProperties
    // does not constrain entries explicitly named by the candidate schema.
    if let Some(value) = expected.get("additionalProperties")
        && let Some(entries) = actual["properties"].as_object()
    {
        for entry in entries.values() {
            schema(value, entry).context("named map value")?;
        }
    }
    if let Some(fields) = expected["properties"].as_object() {
        for (name, child) in fields {
            let field = actual["properties"].get(name);
            let field = if contains(&expected["required"], name) {
                let field = field.with_context(|| format!("missing required field {name}"))?;
                ensure!(
                    contains(&actual["required"], name),
                    "{name} no longer required"
                );
                field
            } else {
                field.with_context(|| format!("missing optional field {name}; check fallback"))?
            };
            schema(child, field).with_context(|| name.clone())?;
        }
    }
    Ok(())
}
