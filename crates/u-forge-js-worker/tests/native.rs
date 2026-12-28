#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::{path::Path, time::Duration};

use futures_lite::future::block_on;
use serde_json::{Value, json};
use u_forge_js_worker::{Failure, Worker};

const HELPER: &str = env!("CARGO_BIN_EXE_u-forge-js-worker");

fn next(worker: &mut Worker) -> Value {
    serde_json::from_str(&block_on(worker.next()).unwrap()).unwrap()
}

fn start(code: &str) -> Worker {
    let mut worker = Worker::spawn(Path::new(HELPER), Duration::from_secs(4)).unwrap();
    assert_eq!(next(&mut worker), json!({"type":"ready"}));
    worker
        .post(json!({"type":"exec","code":code,"tools":["lookup","create","link"]}).to_string())
        .unwrap();
    worker
}

fn reply(worker: &mut Worker, id: u64, result: Value) {
    worker
        .post(json!({"type":"tool_reply","id":id,"result":result}).to_string())
        .unwrap();
}

#[test]
fn link_by_returned_id() {
    let mut worker = start(
        r#"
        const person = JSON.parse(await tools.lookup({name:"A"}));
        const fact = JSON.parse(await tools.create({owner:person.id}));
        const linked = await tools.link({from:person.id,to:fact.id});
        return fact.id + ":" + linked;
    "#,
    );
    for (id, name, args, text) in [
        (1, "lookup", json!({"name":"A"}), r#"{"id":"p7"}"#),
        (2, "create", json!({"owner":"p7"}), r#"{"id":"f42"}"#),
        (3, "link", json!({"from":"p7","to":"f42"}), "true"),
    ] {
        assert_eq!(
            next(&mut worker),
            json!({"type":"call_tool","id":id,"name":name,"args":args})
        );
        reply(&mut worker, id, json!({"status":"ok","text":text}));
    }
    assert_eq!(
        next(&mut worker),
        json!({"type":"done","ok":true,"value":"f42:true","error":null})
    );
    assert_eq!(block_on(worker.next()), Err(Failure::Gone));
}

#[test]
fn related_and_help_accept_uuid_and_whitespace_variants() {
    let mut worker = start(
        r#"
        const id = "ABCDEF12-1234-5678-ABCD-1234567890AB";
        for (const ref of [id, id.replaceAll("-", ""), "{" + id + "}", "urn:uuid:" + id]) {
            const [edge] = (await graph.related(ref)).items;
            if (edge.direction !== "out" || edge.other !== "target") return false;
        }
        return !!help("  JoIn\t\n\u00a0anchored  ")["graph.related"] &&
            !!help("  ")["graph.resolve"] && !help("join absent")["graph.related"];
    "#,
    );
    let page = json!({"items":[{"from":"abcdef12-1234-5678-abcd-1234567890ab","to":"target"}]});
    for id in 1..=4 {
        let call = next(&mut worker);
        assert_eq!(call["args"]["op"], "edges");
        reply(
            &mut worker,
            id,
            json!({"status":"ok","text":page.to_string()}),
        );
    }
    assert_eq!(next(&mut worker)["value"], "true");
}

#[test]
fn denial_comes_from_host_not_script() {
    let mut worker = start(
        r#"
        for (const name of ["unknown", "edit_schema"]) {
            try { await tools[name]({admin:true}); }
            catch (error) { console.warn(error.message); }
        }
    "#,
    );
    for (id, name) in [(1, "unknown"), (2, "edit_schema")] {
        let call = next(&mut worker);
        assert_eq!(call["name"], name);
        assert_eq!(call["args"], json!({"admin":true}));
        reply(
            &mut worker,
            id,
            json!({"status":"error","message":"denied"}),
        );
        assert_eq!(next(&mut worker), json!({"type":"log","text":"denied"}));
    }
    assert_eq!(next(&mut worker)["value"], "");
}
