//! What a generated script and the next provider dispatch actually see.
use super::*;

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
            assert!(hint.contains("return await main()") && hint.contains("No write committed"));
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
        let code = format!(
            r#"
            const a = await graph.resolve('Mara'), b = await graph.resolve('Siv');
            const type = 'shared_with', changes = {{message:'Check the other route.'}};
            async function readLinks() {{ {read} return links; }}
            const [e] = await readLinks();
            {update}
            const [saved] = await readLinks();
            async function personal() {{ {view} }}
            return {{saved, page:await personal()}};
        "#
        );
        let created = continuation(&host.respond(1, Some(&code), &mut reserve).await, 0, AUTHOR)?;
        let changed = continuation(&host.respond(2, None, &mut reserve).await, 1, &code)?;
        let result: Value =
            serde_json::from_str(changed["value"].as_str().context("example failed")?)?;
        finish(run, &[created, changed.clone()], Some("Recorded.")).await?;
        let attempts = report.resolve();
        assert_eq!(attempts.len(), 6);
        let receipt = saved_receipt(&attempts[5], 4, WriteOperation::UpdateLink, false);
        assert_eq!(changed["committed"], json!([receipt]));
        let edge = graph
            .get_all_edges()?
            .into_iter()
            .find(|e| e.from_anchor.is_some())
            .unwrap();
        assert_eq!(edge.metadata["message"], "Check the other route.");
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
                .any(|r| r["kind"] == "speech" && r["message"] == edge.metadata["message"])
        );
        Ok(())
    })
    .await?
}
