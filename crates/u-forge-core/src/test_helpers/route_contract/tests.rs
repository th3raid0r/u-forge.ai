use super::*;
use serde_json::json;

// Expand the reviewed subset into a synthetic wire fixture, not a recording.
// Add unknown metadata at every level and use different registration order.
fn fixture() -> Vec<Value> {
    serde_json::from_str::<Vec<Route>>(BASELINE)
        .unwrap()
        .into_iter()
        .rev()
        .map(|r| {
            let mut args = vec![json!({"name":"extra","required":false})];
            for (name, mut arg) in r.args {
                arg["name"] = json!(name);
                args.push(arg);
            }
            let mut responses = vec![json!({"format":"Extra"})];
            for (format, schema) in r.responses {
                responses.push(json!({"format":format,"schema":schema}));
            }
            let errors: Vec<_> = r
                .errors
                .into_iter()
                .map(|(status, code)| json!({"status":status,"code":code}))
                .collect();
            json!({
                "methods":[r.method], "prefixes":r.prefixes, "paths":["alias",r.path],
                "request_format":r.request_format, "error_format":r.error_format,
                "args":args, "responses":responses, "errors":errors,
                "examples":[{"ignored":"PRIVATE_CANARY"}],
            })
        })
        .collect()
}

fn route<'a>(routes: &'a mut [Value], path: &str) -> &'a mut Value {
    routes
        .iter_mut()
        .find(|r| contains(&r["paths"], path))
        .unwrap()
}

fn response<'a>(routes: &'a mut [Value], path: &str, format: &str) -> &'a mut Value {
    let response = route(routes, path)["responses"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|r| r["format"] == format)
        .unwrap();
    &mut response["schema"]
}

#[test]
fn additive_unknowns_are_compatible_but_loss_of_catalog_identity_is_not() {
    let mut routes = fixture();
    routes.push(json!({"paths":["unrelated"]}));
    let model = &mut response(&mut routes, "models", "Json")["properties"]["data"]["items"];
    model["properties"]["future"] = json!({"type":"string"});
    model["required"].as_array_mut().unwrap().reverse();
    response(&mut routes, "chat/completions", "EventStream")["oneOf"]
        .as_array_mut()
        .unwrap()
        .reverse();
    check(&routes).unwrap();

    response(&mut routes, "models", "Json")["properties"]["data"]["items"]["properties"]
        .as_object_mut()
        .unwrap()
        .remove("id");
    let report = check(&routes).unwrap_err().to_string();
    assert!(
        report.contains("LemonadeServerCatalog") && report.contains("missing required field id")
    );
    assert!(report.contains("Hold the pin") && !report.contains("PRIVATE_CANARY"));
}

#[test]
fn health_capacity_map_consumes_named_values_too() {
    let mut routes = fixture();
    response(&mut routes, "health", "Json")["properties"]["max_models"]["properties"] = json!({
        "llm": {"type": "integer"},
        "PRIVATE_CANARY": {"type": "integer"}
    });
    check(&routes).unwrap();

    for key in ["llm", "PRIVATE_CANARY"] {
        let mut changed = routes.clone();
        response(&mut changed, "health", "Json")["properties"]["max_models"]["properties"][key] =
            json!({"type": "string"});
        let report = check(&changed).unwrap_err().to_string();
        assert!(report.contains("max_models") && report.contains("changed type"));
        assert!(!report.contains("PRIVATE_CANARY"));
    }
}

#[test]
fn request_drift_is_actionable_without_echoing_candidate_values() {
    let mut routes = fixture();
    let models = route(&mut routes, "models");
    models["args"][1]["supported"] = json!("not_available");
    let load = route(&mut routes, "load");
    load["args"][0] = json!({"name":"PRIVATE_CANARY","required":true});
    route(&mut routes, "unload")["errors"] = json!([]);
    let report = check(&routes).unwrap_err().to_string();
    assert!(report.contains("argument show_all: changed supported"));
    assert!(report.contains("LoadRequest") && report.contains("new required argument"));
    assert!(report.contains("unload_chat_acknowledged") && report.contains("HTTP 404"));
    assert!(!report.contains("PRIVATE_CANARY"));
}

#[test]
fn review_weaker_guarantees_and_newly_documented_exceptions() {
    let mut routes = fixture();
    let downloads = response(&mut routes, "downloads", "Json");
    downloads["items"]["required"] = json!(["id", "model_name", "status"]);
    let rerank = route(&mut routes, "rerank");
    rerank["args"][0] = json!({"name":"top_n","required":false});
    let load = response(&mut routes, "load", "Json");
    load["oneOf"][0]["properties"]["status"]["const"] = json!("PRIVATE_CANARY");
    let report = check(&routes).unwrap_err().to_string();
    assert!(report.contains("running no longer required"));
    assert!(report.contains("previously undocumented argument top_n"));
    assert!(report.contains("status: changed const") && !report.contains("PRIVATE_CANARY"));
}

#[test]
fn wire_formats_options_and_stream_variants_are_consumed_contracts() {
    let mut routes = fixture();
    route(&mut routes, "audio/transcriptions")["request_format"] = json!("Json");
    route(&mut routes, "audio/speech")["responses"] = json!([]);
    let health = response(&mut routes, "health", "Json");
    *health
        .pointer_mut("/properties/all_models_loaded/items/properties/recipe_options/type")
        .unwrap() = json!("string");
    let stream = response(&mut routes, "chat/completions", "EventStream");
    let delta = stream
        .pointer_mut("/oneOf/0/properties/choices/items/properties/delta/properties")
        .unwrap();
    delta.as_object_mut().unwrap().remove("tool_calls");
    let report = check(&routes).unwrap_err().to_string();
    assert!(report.contains("changed request format") && report.contains("missing Binary"));
    assert!(report.contains("recipe_options: changed type"));
    assert!(report.contains("GraphAgent") && report.contains("EventStream"));
    assert!(report.contains("missing optional field tool_calls; check fallback"));
}
