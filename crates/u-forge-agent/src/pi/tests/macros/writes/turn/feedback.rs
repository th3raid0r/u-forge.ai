//! What a generated script and the next provider dispatch actually see.
use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn malformed_create_and_link_explain_the_expected_values() -> Result<()> {
    timeout(Duration::from_secs(15), async {
        let (_dir, graph) = authoring()?;
        let host = Provider::new(graph.clone()).await?;
        let (run, report) = host.start(graph.begin_mutation_run(None, true)?);
        let mut reserve = 65_536;
        let code = r#"
            const actor = {name:'Mara',object_type:'actor'};
            try { await graph.upsert_node({node:actor}); } catch {}
            return await graph.upsert_edge({source:actor,target:'Guild',edge_type:'member_of'});
        "#;
        host.respond(0, Some(code), &mut reserve).await;
        let result = continuation(&host.respond(1, None, &mut reserve).await, 0, code)?;
        finish(run, std::slice::from_ref(&result), None).await?;
        assert_eq!(result["refused"], json!([1, 2]));
        assert_eq!(result["committed"], json!([]));
        let node = result["write_refusals"]["1"]["reason"].as_str().unwrap();
        assert!(
            node.contains("top-level") && node.contains("object_type"),
            "{node}"
        );
        let edge = result["write_refusals"]["2"]["reason"].as_str().unwrap();
        assert!(
            edge.contains("node.id") && edge.contains("receipt.node_id"),
            "{edge}"
        );
        assert!(result["error"].as_str().unwrap().contains(edge));
        assert_eq!(report.resolve().len(), 2);
        assert!(graph.get_all_objects()?.is_empty());
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn empty_results_and_malformed_calls_reach_the_issuer() -> Result<()> {
    timeout(Duration::from_secs(20), async {
        let (_dir, graph) = authoring()?;
        let host = Provider::new(graph.clone()).await?;
        let (run, report) = host.start(graph.begin_mutation_run(None, true)?);
        let mut reserve = 65_536;
        let body = "async function main(){return await graph.read({op:'stats'});}";
        let lost = format!("{body} main();");
        let returned = format!("{body} return await main();");
        let scripts = [
            lost.as_str(),
            returned.as_str(),
            "await graph.upsert_node({name:'Sender',object_type:'actor'});",
            "const a=await graph.resolve('Sender'); return await graph.items(a,'shared_with');",
            "const a=await graph.resolve('Sender'); return await graph.viewpoint(a.id,a.id);",
            "const e={}; return await graph.edit(e.id,{message:'New'});",
            "await graph.read({op:'stats'});",
        ];
        let request = host.respond(0, Some(scripts[0]), &mut reserve).await;
        let system = request["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("Call codemode") && !system.contains("run_js"));
        let mut results = Vec::new();
        for (i, script) in scripts.iter().enumerate() {
            let request = host
                .respond(i + 1, scripts.get(i + 1).copied(), &mut reserve)
                .await;
            let result = continuation(&request, i, script)?;
            results.push(result);
        }
        finish(run, &results, Some("Recorded.")).await?;
        let attempts = report.resolve();
        assert_eq!(attempts.len(), 2);
        let receipt = saved_receipt(&attempts[0], 1, WriteOperation::UpsertNode, false);
        assert_eq!(results[2]["committed"], json!([receipt]));
        assert_eq!(results[0]["committed"], json!([]));
        assert_eq!(results[0]["refused"], json!([]));
        assert_eq!(results[0]["value"], "");
        assert_eq!(
            serde_json::from_str::<Value>(results[1]["value"].as_str().unwrap())?,
            json!({"nodes":0,"relationships":0})
        );
        for i in [0, 6] {
            let hint = results[i]["feedback"]
                .as_str()
                .context("silent empty result")?;
            assert!(hint.contains("return await main()") && hint.contains("No committed receipt"));
            assert_eq!(results[i]["value"], "");
            assert!(results[i].get("error").is_none());
        }
        assert!(results[1].get("feedback").is_none());
        assert_eq!(results[2]["value"], "");
        assert!(
            results[2]["feedback"]
                .as_str()
                .unwrap()
                .contains("Read back")
        );
        assert!(
            results[3]["error"]
                .as_str()
                .unwrap()
                .contains("graph.related")
        );
        assert!(
            results[4]["error"]
                .as_str()
                .unwrap()
                .contains("viewpoint_id:")
        );
        assert_eq!(results[5]["refused"], json!([1]));
        let WriteStatus::Refused(reason) = attempts[1].status else {
            panic!("{attempts:?}")
        };
        assert_eq!(results[5]["write_refusals"]["1"]["reason"], reason);
        assert!(reason.contains("op:'update'") && reason.contains("version"));
        assert!(results[5]["error"].as_str().unwrap().contains("graph.edit"));
        assert_eq!(graph.get_all_objects()?.len(), 1);
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn caught_publication_error_leaves_the_empty_result_unconfirmed() -> Result<()> {
    timeout(Duration::from_secs(15), async {
        let (dir, graph) = authoring()?;
        rusqlite::Connection::open(dir.path().join("knowledge.db"))?.execute_batch(
            "CREATE TRIGGER fail_receipt BEFORE INSERT ON mutation_receipts
             BEGIN SELECT RAISE(ABORT, 'receipt insertion failed'); END;",
        )?;
        let host = Provider::new(graph.clone()).await?;
        let (run, report) = host.start(graph.begin_mutation_run(None, true)?);
        let mut reserve = 65_536;
        let code = "try { await graph.upsert_node({name:'Sender',object_type:'actor'}); } catch {}";
        host.respond(0, Some(code), &mut reserve).await;
        let result = continuation(&host.respond(1, None, &mut reserve).await, 0, code)?;
        finish(run, std::slice::from_ref(&result), Some("Recorded.")).await?;
        assert!(matches!(
            report.resolve().as_slice(),
            [WriteAttempt {
                operation: WriteOperation::UpsertNode,
                script_call: Some(1),
                status: WriteStatus::Unconfirmed
            }]
        ));
        assert!(graph.get_all_objects()?.is_empty());
        assert_eq!(result["value"], "");
        assert_eq!(result["committed"], json!([]));
        assert_eq!(result["refused"], json!([1]));
        assert!(result.get("write_refusals").is_none());
        let feedback = result["feedback"].as_str().unwrap();
        assert!(
            feedback.contains("No committed receipt") && !feedback.contains("No write committed"),
            "{result}"
        );
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn issued_relationship_examples_update_and_verify_a_real_link() -> Result<()> {
    timeout(Duration::from_secs(20), async {
        let (_dir, graph) = authoring()?;
        let host = Provider::new(graph.clone()).await?;
        let (run, report) = host.start(graph.begin_mutation_run(None, true)?);
        let mut reserve = 65_536;
        let request = host.respond(0, Some(AUTHOR), &mut reserve).await;
        let description = request["tools"][0]["function"]["description"]
            .as_str()
            .unwrap();
        // Run the snippets from the actual declaration, not a hand-written copy.
        let example = |prefix: &str| {
            description
                .split('`')
                .find(|s| s.starts_with(prefix))
                .unwrap()
        };
        let read = example("const links");
        let update = example("await graph.edit");
        let view = example("return await graph.viewpoint");
        let script = |edit: &str| {
            format!(
                r#"
            const a = await graph.resolve('Mara'), b = await graph.resolve('Siv');
            const type = 'shared_with', changes = {{message:'Check the other route.',when:'at dawn'}};
            async function readLinks() {{ {read} return links; }}
            const [e] = await readLinks();
            {edit}
            const [saved] = await readLinks();
            async function personal() {{ {view} }}
            return {{saved, page:await personal()}};
        "#
            )
        };
        let missing = script(
            "await graph.edit({op:'update',version:e.version,edge:{
            edge_type:e.edge_type,from:{id:e.from,anchor:e.from_anchor},to:{id:e.to}},
            metadata:{...e.metadata,...changes}});",
        );
        let created = continuation(
            &host.respond(1, Some(&missing), &mut reserve).await,
            0,
            AUTHOR,
        )?;
        let (socket, retry) = host.request(2, &mut reserve).await;
        let failed = continuation(&retry, 1, &missing)?;
        assert_eq!(failed["committed"], json!([]));
        assert_eq!(failed["refused"], json!([4]));
        let reason = failed["write_refusals"]["4"]["reason"].as_str().unwrap();
        assert!(failed["error"].as_str().unwrap().contains(reason));
        let target = "to:{id:e.to,anchor:e.to_anchor??null}";
        assert!(
            reason.contains("edge.to.anchor") && reason.contains(target),
            "{reason}"
        );
        assert!(update.contains(target));
        let revision = graph.canvas_revision();
        let code = script(update);
        send(socket, 2, Some(&code)).await;
        let answer = host.respond(3, None, &mut reserve).await;
        assert_eq!(continuation(&answer, 1, &missing)?, failed);
        let changed = continuation(&answer, 2, &code)?;
        // Inspect the fitted request after a real update, not just the JS return.
        let system = answer["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("Never repeat completed work."));
        assert!(!system.contains("Source IDs captured"));
        assert!(failed.get("feedback").is_none());
        for reply in [&changed, &created] {
            let hint = reply["feedback"]
                .as_str()
                .context("missing committed-write guidance")?;
            assert!(
                hint.contains("Do not repeat")
                    && hint.contains("separate operation")
                    && hint.contains("readback")
                    && hint.contains("read only")
                    && hint.contains("unfinished"),
                "{hint}"
            );
        }
        let result: Value =
            serde_json::from_str(changed["value"].as_str().context("example failed")?)?;
        finish(
            run,
            &[created, failed.clone(), changed.clone()],
            Some("Recorded."),
        )
        .await?;
        let attempts = report.resolve();
        assert_eq!(attempts.len(), 7);
        assert_eq!(attempts[5].script_call, Some(4));
        assert!(matches!(attempts[5].status, WriteStatus::Refused(s) if s == reason));
        let receipt = saved_receipt(&attempts[6], 4, WriteOperation::UpdateLink, false);
        assert_eq!(graph.canvas_revision(), revision + 1);
        assert_eq!(graph.get_all_edges()?.len(), 2);
        assert_eq!(changed["committed"], json!([receipt]));
        assert_eq!(changed["refused"], json!([]));
        let edge = graph
            .get_all_edges()?
            .into_iter()
            .find(|e| e.from_anchor.is_some())
            .unwrap();
        assert_eq!(receipt["edges"], json!([EdgeKey::from(&edge)]));
        assert_eq!(
            edge.from_anchor.as_deref(),
            Some(&EdgeAnchor::new("secrets", "tunnel"))
        );
        assert!(edge.to_anchor.is_none());
        assert_eq!(edge.metadata["message"], "Check the other route.");
        assert_eq!(edge.metadata["when"], "at dawn");
        assert_eq!(result["saved"]["metadata"], json!(edge.metadata));
        assert_eq!(
            result["page"],
            json!(graph.viewpoint(Some(edge.to), Some(edge.from), 0, 16)?)
        );
        assert!(
            result["page"]["records"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["kind"] == "speech"
                    && r["message"] == edge.metadata["message"]
                    && r["when"] == edge.metadata["when"])
        );
        Ok(())
    })
    .await?
}
